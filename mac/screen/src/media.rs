// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Each viewer owns its two AVFoundation capture sessions and one serial
//! playback worker. Guest/device I/O never runs in an AppKit action handler.
use crate::ffi::{
    GHScreenUIPtr, cstr, gh_screen_ui_set_media_state, gh_screen_ui_set_volume, take_libc_string,
};
use guesthouse_core::{playback, store};
use libc::{c_char, c_int, c_void};
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

unsafe extern "C" {
    fn gh_capture_create(machine_id: *const c_char, camera: bool) -> *mut c_void;
    fn gh_capture_toggle(capture: *mut c_void);
    fn gh_capture_state(
        capture: *mut c_void,
        enabled: *mut bool,
        busy: *mut bool,
        notice: *mut *mut c_char,
    ) -> bool;
    fn gh_capture_destroy(capture: *mut c_void);
    fn gh_output_tap_open(pid_file: *const c_char, error: *mut *mut c_char) -> *mut c_void;
    fn gh_output_tap_current(tap: *mut c_void) -> bool;
    fn gh_output_tap_update(
        tap: *mut c_void,
        gain: c_int,
        mute: c_int,
        level: *mut c_int,
        muted: *mut bool,
    ) -> *mut c_char;
    fn gh_output_tap_close(tap: *mut c_void);
}

struct Capture(*mut c_void);
// gh_capture_* serialize access and AVFoundation setup on the device's queue.
unsafe impl Send for Capture {}
impl Drop for Capture {
    fn drop(&mut self) {
        unsafe { gh_capture_destroy(self.0) };
    }
}

#[derive(Default)]
struct PlaybackRequests {
    open: bool,
    wake: bool,
    stop: bool,
    desired: Option<(u8, bool)>,
    revision: u64,
}

pub struct MediaControls {
    // Removed before the window is destroyed. An outstanding permission dialog
    // can then complete without starting capture or calling the window.
    captures: Mutex<Option<[Capture; 2]>>,
    requests: Arc<(Mutex<PlaybackRequests>, Condvar)>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl MediaControls {
    pub fn new(id: &str, ui: GHScreenUIPtr) -> Self {
        let id_c = cstr(id);
        let captures =
            [false, true].map(|camera| Capture(unsafe { gh_capture_create(id_c.as_ptr(), camera) }));
        let requests = Arc::new((Mutex::new(PlaybackRequests::default()), Condvar::new()));
        let pid_file =
            store::default_folder().map(|machines| store::run_folder(&machines, id).join("machine.pid"));
        let work = Arc::clone(&requests);
        let ui_addr = ui as usize;
        let id = id.to_owned();
        let worker = thread::Builder::new()
            .name("guesthouse-screen-playback".into())
            .spawn(move || playback_worker(id, pid_file, ui_addr as GHScreenUIPtr, &work))
            .expect("start playback worker");
        Self { captures: Mutex::new(Some(captures)), requests, worker: Mutex::new(Some(worker)) }
    }

    pub fn toggle_capture(&self, camera: bool, ui: GHScreenUIPtr) {
        if let Some(captures) = self.captures.lock().unwrap().as_ref() {
            unsafe { gh_capture_toggle(captures[usize::from(camera)].0) };
        }
        self.update_captures(ui);
    }

    pub fn update_captures(&self, ui: GHScreenUIPtr) {
        if let Some(captures) = self.captures.lock().unwrap().as_ref() {
            for (device, camera) in captures.iter().zip([false, true]) {
                let (mut enabled, mut busy, mut message) = (false, false, ptr::null_mut());
                if !unsafe { gh_capture_state(device.0, &mut enabled, &mut busy, &mut message) } {
                    continue;
                }
                unsafe { gh_screen_ui_set_media_state(ui, camera, enabled, busy, message) };
                unsafe { libc::free(message.cast()) };
            }
        }
    }

    pub fn panel(&self, open: bool) {
        let mut r = self.requests.0.lock().unwrap();
        r.open = open;
        r.wake = true;
        r.revision = r.revision.wrapping_add(1);
        self.requests.1.notify_one();
    }

    pub fn set_gain(&self, gain: u8, muted: bool) {
        let mut r = self.requests.0.lock().unwrap();
        r.desired = Some((gain, muted));
        r.revision = r.revision.wrapping_add(1);
        r.wake = true;
        self.requests.1.notify_one();
    }

    pub fn shutdown(&self) {
        {
            let mut r = self.requests.0.lock().unwrap();
            r.stop = true;
            self.requests.1.notify_one();
        }
        drop(self.captures.lock().unwrap().take());
        if let Some(worker) = self.worker.lock().unwrap().take() {
            let _ = worker.join();
        }
    }
}

struct PlaybackRoute {
    tap: *mut c_void,
    pid_file: Option<PathBuf>,
    release_when_hidden: bool,
}

impl PlaybackRoute {
    fn release(&mut self) {
        if !self.tap.is_null() {
            unsafe { gh_output_tap_close(std::mem::replace(&mut self.tap, ptr::null_mut())) };
        }
        self.release_when_hidden = true;
    }

    fn update(&mut self, id: &str, desired: Option<(u8, bool)>) -> Result<(u8, bool), String> {
        let (gain, mute) = desired.map_or((-1, -1), |(g, m)| (i32::from(g), i32::from(m)));
        if self.tap.is_null() {
            if let playback::Output::Mixer { level, muted } = playback::update(id, desired)? {
                return Ok((level, muted));
            }
            let pid_file = self
                .pid_file
                .as_ref()
                .and_then(|p| p.to_str())
                .ok_or("The VM audio process is unavailable.")?;
            let mut error = ptr::null_mut();
            self.tap = unsafe { gh_output_tap_open(cstr(pid_file).as_ptr(), &mut error) };
            if self.tap.is_null() {
                return Err(unsafe { take_libc_string(error) }
                    .unwrap_or_else(|| "The VM audio process is unavailable.".into()));
            }
        }
        let (mut actual, mut muted) = (-1, false);
        if let Some(reason) =
            unsafe { take_libc_string(gh_output_tap_update(self.tap, gain, mute, &mut actual, &mut muted)) }
        {
            return Err(reason);
        }
        let level = u8::try_from(actual).map_err(|_| "The VM reported an invalid volume.")?;
        self.release_when_hidden = level == 255 && !muted;
        Ok((level, muted))
    }
}

fn playback_worker(
    id: String,
    pid_file: Option<PathBuf>,
    ui: GHScreenUIPtr,
    (lock, wake): &(Mutex<PlaybackRequests>, Condvar),
) {
    let mut route = PlaybackRoute { tap: ptr::null_mut(), pid_file, release_when_hidden: true };
    let mut wait_for_retry = false;
    loop {
        let mut state = lock.lock().unwrap();
        while !state.stop && !state.wake {
            if state.open && !wait_for_retry || !route.tap.is_null() {
                let (s, timeout) = wake.wait_timeout(state, Duration::from_secs(1)).unwrap();
                state = s;
                if timeout.timed_out() {
                    break;
                }
            } else {
                state = wake.wait(state).unwrap();
            }
        }
        if state.stop {
            break;
        }
        if state.wake {
            wait_for_retry = false;
        }
        state.wake = false;
        let open = state.open;
        let desired = state.desired.take();
        let revision = state.revision;
        drop(state);
        if !route.tap.is_null() && !unsafe { gh_output_tap_current(route.tap) } {
            route.release();
        }
        if open || desired.is_some() {
            let result = route.update(&id, desired);
            let state = lock.lock().unwrap();
            if state.open && !state.stop && state.revision == revision {
                match result {
                    Ok((level, muted)) => unsafe {
                        gh_screen_ui_set_volume(ui, level.into(), muted, ptr::null())
                    },
                    Err(reason) => {
                        // Allow time for audio to reach a newly made legacy tap.
                        // A failed permission/route setup requires a new user action.
                        wait_for_retry = route.tap.is_null();
                        unsafe { gh_screen_ui_set_volume(ui, -1, false, cstr(&reason).as_ptr()) };
                    }
                }
            }
        }
        if !open && route.release_when_hidden {
            route.release();
        }
    }
    route.release();
}
