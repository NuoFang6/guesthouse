// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The Rust core of Guesthouse's Mac app. Swift reaches it through the C functions below,
//! declared in `include/guesthouse_core.h`. Answers cross as JSON text, so the interface stays a
//! handful of functions while what they carry grows.
#![cfg(target_os = "macos")]
// Tests read their own sockets with plain `read_line`.
#![cfg_attr(test, allow(clippy::disallowed_methods))]

pub use guesthouse_helper_mac::environment;
pub mod agent;
pub mod agent_api;
pub mod agent_build;
pub mod agent_left;
pub mod agent_log;
pub mod app_windows;
pub mod auto_snapshot;
pub mod carry;
pub mod cli;
pub mod clipboard;
pub mod control;
pub mod create;
pub mod driver_update;
pub mod driver_update_ffi;
pub mod driver_version;
pub mod duplicate;
pub mod extra_disks;
pub mod guest_channel;
pub mod guest_files;
pub mod guest_manage;
pub mod idle;
pub mod input;
pub mod input_ring;
pub mod install;
pub mod keyboard_layout;
pub mod keys;
pub mod lab;
pub mod launch;
pub mod lean;
pub mod link;
pub mod machines_ffi;
pub mod network;
pub mod phase3_ffi;
pub mod phase4_ffi;
pub mod phase5_ffi;
pub mod phase6_ffi;
pub mod playback;
pub mod probe;
pub mod process;
pub mod protocol;
pub mod remote;
pub mod report;
pub mod report_ffi;
pub mod rest;
pub mod rules;
pub mod scan_exclusions;
pub mod screen_size;
pub mod scroll;
pub mod security;
pub mod self_update;
pub mod server;
pub mod share;
pub mod snapshots;
pub mod snapshots_ffi;
pub mod sound;
pub mod start_checks;
pub mod startup;
pub mod state;
pub mod store;
pub mod telemetry;
pub mod throwaway;
pub mod tools;
pub mod updates;
pub mod usb;
mod usb_capture;
pub mod vmm;
mod watch;

use input::{Button, Fit, Input, ModifierChange, Pointer};
use link::Link;
use scroll::Gesture;
use std::ffi::{CStr, CString, c_char};
use std::path::PathBuf;

/// The core's version, from Cargo.toml, with the C string's ending nul.
const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "\0");

/// The core's version as a C string. It is static: the caller must not free it.
#[unsafe(no_mangle)]
pub extern "C" fn guesthouse_core_version() -> *const c_char {
    VERSION.as_ptr().cast()
}

/// The default machines folder, which the caller frees with `guesthouse_string_free`, or null
/// when there is none (no HOME, or a path that is not UTF-8).
#[unsafe(no_mangle)]
pub extern "C" fn guesthouse_machines_folder() -> *mut c_char {
    match store::default_folder().and_then(|path| path.to_str().map(String::from)) {
        // A path from the environment cannot hold a nul, so this never fails.
        Some(path) => CString::new(path).map_or(std::ptr::null_mut(), CString::into_raw),
        None => std::ptr::null_mut(),
    }
}

/// Lists the machines in `folder`, or in the default machines folder when `folder` is null.
/// Returns JSON, either `{"machines": [...], "skipped": [...]}` or `{"error": "..."}`, which
/// the caller frees with `guesthouse_string_free`.
///
/// # Safety
/// `folder` is null or points to a nul-terminated UTF-8 path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_machine_list(folder: *const c_char) -> *mut c_char {
    let folder = if folder.is_null() {
        store::default_folder()
    } else {
        // SAFETY: the caller promises a nul-terminated string.
        let text = unsafe { CStr::from_ptr(folder) };
        text.to_str().ok().map(PathBuf::from)
    };
    let answer = match folder {
        None => error_json("no machines folder: HOME is not set or the path is not UTF-8"),
        Some(folder) => match store::list(&folder) {
            Ok(listing) => serde_json::to_string(&listing).expect("a listing always serialises"),
            Err(error) => error_json(&format!("cannot list {}: {error}", folder.display())),
        },
    };
    into_c_string(answer)
}

/// Frees a string the core returned. Null is allowed and does nothing.
///
/// # Safety
/// `text` is null or a pointer the core returned that has not been freed yet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_string_free(text: *mut c_char) {
    if !text.is_null() {
        // SAFETY: the pointer came from `CString::into_raw` in `into_c_string`.
        drop(unsafe { CString::from_raw(text) });
    }
}

/// A machine's input: what the guest has been told is held, and the binary ring / QMP socket it
/// goes to. Opaque to C. Each call sends at most one command and never waits on QEMU.
pub struct GuesthouseInput {
    input: Input,
    link: Link,
}

/// Starts sending input to the QMP socket at `path` (or sibling `input.ring` when available).
/// Returns null when `path` is null or not UTF-8. The socket need not exist yet: it is tried every
/// second.
///
/// # Safety
/// `path` is null or points to a nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_input_open(path: *const c_char) -> *mut GuesthouseInput {
    if path.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: the caller promises a nul-terminated string.
    let Ok(path) = unsafe { CStr::from_ptr(path) }.to_str() else {
        return std::ptr::null_mut();
    };
    let handle = GuesthouseInput { input: Input::default(), link: Link::open(PathBuf::from(path)) };
    Box::into_raw(Box::new(handle))
}

/// The pointer is at (`x`, `y`) in a view of `view_width` by `view_height`, from its top left,
/// showing a picture of `picture_width` by `picture_height` fitted inside it.
///
/// # Safety
/// As for every `guesthouse_input_` call: `handle` is null or open, and used by one thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_input_pointer(
    handle: *mut GuesthouseInput,
    x: f64,
    y: f64,
    view_width: f64,
    view_height: f64,
    picture_width: f64,
    picture_height: f64,
) {
    let fit = Fit { view_width, view_height, picture_width, picture_height };
    // SAFETY: as the caller promises.
    if let Some(handle) = unsafe { handle.as_mut() }
        && let Some((px, py)) = handle.input.pointer_pos(fit, x, y)
    {
        handle.link.send_abs(px, py);
    }
}

/// Button `number` (0 left, 1 right, 2 middle, 3 side, 4 extra) went down or up. Others are ignored.
///
/// # Safety
/// See `guesthouse_input_pointer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_input_button(handle: *mut GuesthouseInput, number: u32, down: bool) {
    let Some(button) = Button::from_number(number) else {
        return;
    };
    // SAFETY: as the caller promises.
    if let Some(handle) = unsafe { handle.as_mut() }
        && handle.input.button_change(button, down)
    {
        handle.link.send_button(button, down);
    }
}

/// A scroll, in points when `precise` and in lines when not. `gesture` is 1 when a gesture
/// begins, 2 when it (or its momentum) ends, and 0 for the rest.
///
/// # Safety
/// See `guesthouse_input_pointer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_input_scroll(
    handle: *mut GuesthouseInput,
    dx: f64,
    dy: f64,
    precise: bool,
    gesture: u32,
) {
    let gesture = Gesture::from_code(gesture);
    // SAFETY: as the caller promises.
    if let Some(handle) = unsafe { handle.as_mut() } {
        let notches = handle.input.scroll_notches(dx, dy, precise, gesture);
        handle.link.send_wheel(notches);
    }
}

/// A key with macOS key code `code` went down or up.
///
/// # Safety
/// See `guesthouse_input_pointer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_input_key(handle: *mut GuesthouseInput, code: u16, down: bool) {
    // SAFETY: as the caller promises.
    if let Some(handle) = unsafe { handle.as_mut() }
        && let Some((qcode, linux)) = handle.input.key_change(code, down)
    {
        handle.link.send_key(qcode, linux, down);
    }
}

/// The modifier key `code` changed, and its kind of modifier is now on or off.
///
/// # Safety
/// See `guesthouse_input_pointer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_input_modifier(handle: *mut GuesthouseInput, code: u16, flag_on: bool) {
    // SAFETY: as the caller promises.
    if let Some(handle) = unsafe { handle.as_mut() } {
        match handle.input.modifier_change(code, flag_on) {
            ModifierChange::None => {}
            ModifierChange::Key { qcode, linux, down } => handle.link.send_key(qcode, linux, down),
            ModifierChange::Tap { qcode, linux } => handle.link.send_key_tap(qcode, linux),
        }
    }
}

/// Lets go of every key and button the guest was told is held.
///
/// # Safety
/// See `guesthouse_input_pointer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_input_release_all(handle: *mut GuesthouseInput) {
    // SAFETY: as the caller promises.
    if let Some(handle) = unsafe { handle.as_mut() } {
        let (keys, buttons) = handle.input.release_all_raw();
        handle.link.send_release_all(&keys, &buttons);
    }
}

/// Whether the machine has the mouse the pointer is taken with: false until QEMU has said which
/// pointers it has, and for a machine started without one.
///
/// # Safety
/// See `guesthouse_input_pointer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_input_has_mouse(handle: *const GuesthouseInput) -> bool {
    // SAFETY: as the caller promises.
    unsafe { handle.as_ref() }.is_some_and(|handle| handle.link.has_mouse())
}

/// The window took the pointer for the guest (`taken`), or gave it back. While it is taken,
/// motion goes to the machine's mouse (`guesthouse_input_motion`), buttons and the wheel with
/// it, and positions are dropped. Returns whether the pointer is taken afterwards: it is not
/// taken for a machine with no mouse.
///
/// # Safety
/// See `guesthouse_input_pointer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_input_take_pointer(handle: *mut GuesthouseInput, taken: bool) -> bool {
    // SAFETY: as the caller promises.
    let Some(handle) = (unsafe { handle.as_mut() }) else {
        return false;
    };
    let taken = taken && handle.link.has_mouse();
    if taken != handle.input.taken() {
        // The buttons are let go on the device they went down on, and then the other is first.
        let buttons = handle.input.take_pointer_buttons(taken);
        handle.link.send_release_all(&[], &buttons);
        handle.link.point_with(if taken { Pointer::Mouse } else { Pointer::Tablet });
    }
    taken
}

/// The pointer moved by (`dx`, `dy`) points, right and down being positive. Dropped unless the
/// pointer is taken.
///
/// # Safety
/// See `guesthouse_input_pointer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_input_motion(handle: *mut GuesthouseInput, dx: f64, dy: f64) {
    // SAFETY: as the caller promises.
    if let Some(handle) = unsafe { handle.as_mut() }
        && let Some((x, y)) = handle.input.motion_delta(dx, dy)
    {
        handle.link.send_motion(x, y);
    }
}

/// Lets go of everything held and gives the pointer back, then closes the socket once that is
/// written. Null is allowed.
///
/// # Safety
/// `handle` is null or open; it is not used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_input_close(handle: *mut GuesthouseInput) {
    if handle.is_null() {
        return;
    }
    // SAFETY: the pointer came from `Box::into_raw` in `guesthouse_input_open`.
    let mut handle = unsafe { Box::from_raw(handle) };
    let (keys, mut buttons) = handle.input.release_all_raw();
    buttons.extend(handle.input.take_pointer_buttons(false));
    handle.link.send_release_all(&keys, &buttons);
}

/// A Linux or Windows machine's clipboard port, for the window that shows the machine. Opaque to C.
/// No call waits on QEMU or on the guest.
pub struct GuesthouseClipboard(clipboard::Clipboard);

/// Starts sharing text with the guest of machine `id` through the socket at `path`, which need not
/// exist yet: it is tried every second. Nothing passes while the machine's `clipboard` setting is
/// off, whatever is asked of the handle. Returns null when either is null, not UTF-8 or not known.
///
/// # Safety
/// `path` and `id` are null or point to nul-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_clipboard_open(
    path: *const c_char,
    id: *const c_char,
) -> *mut GuesthouseClipboard {
    if path.is_null() || id.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: the caller promises nul-terminated strings.
    let (Ok(path), Ok(id)) =
        (unsafe { CStr::from_ptr(path) }.to_str(), unsafe { CStr::from_ptr(id) }.to_str())
    else {
        return std::ptr::null_mut();
    };
    let Some(machines) = store::default_folder() else { return std::ptr::null_mut() };
    let settings = store::default_folder_of(&machines, id).join(store::MACHINE_FILE);
    Box::into_raw(Box::new(GuesthouseClipboard(clipboard::Clipboard::open(PathBuf::from(path), settings))))
}

/// The Mac's clipboard holds `text`. It goes to the guest unless both ends have it already, or it
/// is empty, not UTF-8 or more than the clipboard passes.
///
/// # Safety
/// `handle` is null or open, and `text` is null or points to a nul-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_clipboard_offer(handle: *const GuesthouseClipboard, text: *const c_char) {
    // SAFETY: as the caller promises.
    let (Some(handle), false) = (unsafe { handle.as_ref() }, text.is_null()) else { return };
    // SAFETY: the caller promises a nul-terminated string.
    if let Ok(text) = unsafe { CStr::from_ptr(text) }.to_str() {
        handle.0.offer(text);
    }
}

/// What the guest copied since the last call, or null when it copied nothing. Free it with
/// `guesthouse_string_free`.
///
/// # Safety
/// `handle` is null or open.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_clipboard_take(handle: *const GuesthouseClipboard) -> *mut c_char {
    // SAFETY: as the caller promises.
    let text = unsafe { handle.as_ref() }.and_then(|handle| handle.0.take());
    // A text with a nul in it is never kept for the Mac.
    text.and_then(|text| CString::new(text).ok()).map_or(std::ptr::null_mut(), CString::into_raw)
}

/// Closes the socket. Null is allowed.
///
/// # Safety
/// `handle` is null or open; it is not used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_clipboard_close(handle: *mut GuesthouseClipboard) {
    if !handle.is_null() {
        // SAFETY: the pointer came from `Box::into_raw` in `guesthouse_clipboard_open`.
        drop(unsafe { Box::from_raw(handle) });
    }
}

pub(crate) fn error_json(message: &str) -> String {
    serde_json::json!({ "error": message }).to_string()
}

pub(crate) fn into_c_string(text: String) -> *mut c_char {
    // JSON escapes control characters, so serde_json's output never holds a nul.
    CString::new(text).expect("JSON has no nul").into_raw()
}
