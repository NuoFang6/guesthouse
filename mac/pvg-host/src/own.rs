// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Surfaces Kosmodrom's library keeps itself (Mesa's `bridge/remote/PROTOCOL.md` section 7,
//! protocol 1.9): a guest's kernel names a surface's pages to the library. The library hands out a
//! Metal texture over those pages ([`Texture`]), and the frame export copies it into a slot on a
//! queue of its own ([`Queue`]), on the system's default Metal device, which is the library's and
//! the one the slots are made on.

use crate::display::Showing;
use std::ffi::c_void;

/// `KOSM_SURFACE_OWN` of kosm_protocol.h: a mapping id with it names a surface the library keeps.
pub const OWN: u32 = 0x8000_0000;

/// What a slot's texture has to allow where no display draws into it: a render target that can be
/// read, as a copy's destination needs no more (`MTLTextureUsageShaderRead | RenderTarget`).
pub const SLOT_USAGE: u64 = 0x1 | 0x4;

unsafe extern "C" {
    fn pvg_own_queue_new() -> *mut c_void;
    fn pvg_own_queue_device(queue: *mut c_void) -> *mut c_void;
    fn pvg_own_release(object: *mut c_void);
    fn pvg_own_show_texture(
        queue: *mut c_void,
        from: *mut c_void,
        texture: *mut c_void,
        wait_event: *mut c_void,
        wait_value: u64,
        event: *mut c_void,
        signal_value: u64,
        ready: Option<extern "C" fn(*mut c_void)>,
        ready_context: *mut c_void,
        done: extern "C" fn(*mut c_void, bool, u64),
        done_context: *mut c_void,
    ) -> i32;
    fn pvg_own_show_direct(
        queue: *mut c_void,
        wait_event: *mut c_void,
        wait_value: u64,
        event: *mut c_void,
        signal_value: u64,
        ready: Option<extern "C" fn(*mut c_void)>,
        ready_context: *mut c_void,
        done: extern "C" fn(*mut c_void, bool, u64),
        done_context: *mut c_void,
    ) -> i32;
}

/// Run right before a copy is committed, and when the GPU is done with it (completed, gpu_ns).
pub type Ready = Box<dyn FnOnce() + Send>;
pub type Done = Box<dyn FnOnce(bool, u64) + Send>;

extern "C" fn ready(context: *mut c_void) {
    // SAFETY: the context is the box `Queue::show` leaked for this one call.
    let ready = unsafe { Box::from_raw(context.cast::<Ready>()) };
    ready();
}

extern "C" fn done(context: *mut c_void, completed: bool, gpu_ns: u64) {
    // SAFETY: as in `ready`.
    let done = unsafe { Box::from_raw(context.cast::<Done>()) };
    done(completed, gpu_ns);
}

/// A texture of the library's over a surface it keeps, held once. It holds the surface's pages:
/// the guest's free of that surface is answered only after this is dropped and the GPU is done
/// with every copy that read it.
pub struct Texture(*mut c_void);

// SAFETY: a Metal texture may be used and released from any thread.
unsafe impl Send for Texture {}
// SAFETY: as above; nothing here changes it.
unsafe impl Sync for Texture {}

impl Texture {
    /// Takes over the hold `kosm_host_own_surface_texture` handed out; `None` for null.
    ///
    /// # Safety
    ///
    /// `texture` is null or an `MTLTexture` retained once for the caller.
    pub unsafe fn from_retained(texture: *mut c_void) -> Option<Self> {
        (!texture.is_null()).then_some(Self(texture))
    }
}

impl Drop for Texture {
    fn drop(&mut self) {
        // SAFETY: the hold is this value's own.
        unsafe { pvg_own_release(self.0) };
    }
}

/// A shared event from Kosmodrom's library to wait on before reading a surface's pixels.
pub struct WaitEvent(*mut c_void);

// SAFETY: an `MTLSharedEvent` may be used and released from any thread.
unsafe impl Send for WaitEvent {}
// SAFETY: as above; nothing here mutates it through `&WaitEvent`.
unsafe impl Sync for WaitEvent {}

impl WaitEvent {
    /// Takes over the hold the library handed out; `None` for null.
    ///
    /// # Safety
    ///
    /// `event` is null or an `MTLSharedEvent` retained once for the caller.
    pub unsafe fn from_retained(event: *mut c_void) -> Option<Self> {
        (!event.is_null()).then_some(Self(event))
    }

    pub fn as_ptr(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for WaitEvent {
    fn drop(&mut self) {
        // SAFETY: the hold is this value's own.
        unsafe { pvg_own_release(self.0) };
    }
}

/// A helper-owned `IOSurfaceRef` backing a scanout surface for zero-copy direct export.
pub struct IoSurface(*mut c_void);

// SAFETY: an `IOSurfaceRef` is reference-counted and thread-safe to retain/release/pass.
unsafe impl Send for IoSurface {}
// SAFETY: as above; nothing mutates the surface handle through `&IoSurface`.
unsafe impl Sync for IoSurface {}

impl IoSurface {
    /// Takes over the retained `IOSurfaceRef` from `kosm_host_own_surface_iosurface`; `None` for null.
    ///
    /// # Safety
    ///
    /// `surface` is null or an `IOSurfaceRef` retained once for the caller.
    pub unsafe fn from_retained(surface: *mut c_void) -> Option<Self> {
        (!surface.is_null()).then_some(Self(surface))
    }

    pub fn as_ptr(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for IoSurface {
    fn drop(&mut self) {
        // SAFETY: the hold is this value's own.
        unsafe { pvg_own_release(self.0) };
    }
}

/// A command queue for the copies, on the system's default Metal device.
pub struct Queue(*mut c_void);

// SAFETY: a Metal command queue may be used from any thread.
unsafe impl Send for Queue {}

impl Queue {
    pub fn new() -> Option<Self> {
        // SAFETY: the call takes nothing and hands back a hold of its own, or null.
        let queue = unsafe { pvg_own_queue_new() };
        (!queue.is_null()).then_some(Self(queue))
    }

    /// The `MTLDevice` the slots' textures have to be made on. It lives as long as the queue.
    pub fn metal_device(&self) -> *mut c_void {
        // SAFETY: the queue is live; the call only reads it.
        unsafe { pvg_own_queue_device(self.0) }
    }

    /// Copies `from` into `texture`, a slot's, on the GPU and without waiting. The shim checks
    /// both before anything is touched. With `event` it signals the shared event and runs the
    /// closure right before the commit. Unless it returns [`Showing::Committed`], neither closure
    /// is called.
    ///
    /// # Safety
    ///
    /// `texture` must be a live `MTLTexture`, `event` if given a live `MTLSharedEvent`, and both
    /// must stay alive until `done` runs.
    pub unsafe fn show(
        &self,
        from: &Texture,
        texture: *mut c_void,
        wait: Option<(&WaitEvent, u64)>,
        event: Option<(*mut c_void, u64, Ready)>,
        when_done: Done,
    ) -> Showing {
        let raw_done = Box::into_raw(Box::new(when_done)).cast();
        let (wait_event, wait_value) = match wait {
            Some((wait_ev, val)) if val > 0 => (wait_ev.as_ptr(), val),
            _ => (std::ptr::null_mut(), 0),
        };
        let (event, signal_value, raw_ready): (_, _, *mut c_void) = match event {
            Some((event, value, ready)) => (event, value, Box::into_raw(Box::new(ready)).cast()),
            None => (std::ptr::null_mut(), 0, std::ptr::null_mut()),
        };
        // SAFETY: the queue and `from` are live and the caller vouches for the texture and the
        // events; `ready` and `done` take their boxes back when the copy is committed, and both
        // are reclaimed below when it is not.
        let outcome = unsafe {
            pvg_own_show_texture(
                self.0,
                from.0,
                texture,
                wait_event,
                wait_value,
                event,
                signal_value,
                (!raw_ready.is_null()).then_some(ready as extern "C" fn(*mut c_void)),
                raw_ready,
                done,
                raw_done,
            )
        };
        if outcome == 0 {
            return Showing::Committed;
        }
        // SAFETY: nothing was committed, so neither box was handed on.
        unsafe {
            if !raw_ready.is_null() {
                drop(Box::from_raw(raw_ready.cast::<Ready>()));
            }
            drop(Box::from_raw(raw_done.cast::<Done>()));
        }
        if outcome == 3 { Showing::Failed } else { Showing::Refused }
    }

    /// Zero-copy fence handoff on the export GPU queue: waits on `wait` and optionally signals
    /// `event` without encoding any GPU blit or pixel copy.
    ///
    /// # Safety
    ///
    /// `event` if given must be a live `MTLSharedEvent` staying alive until `when_done` runs.
    pub unsafe fn show_direct(
        &self,
        wait: Option<(&WaitEvent, u64)>,
        event: Option<(*mut c_void, u64, Ready)>,
        when_done: Done,
    ) -> Showing {
        let raw_done = Box::into_raw(Box::new(when_done)).cast();
        let (wait_event, wait_value) = match wait {
            Some((wait_ev, val)) if val > 0 => (wait_ev.as_ptr(), val),
            _ => (std::ptr::null_mut(), 0),
        };
        let (event, signal_value, raw_ready): (_, _, *mut c_void) = match event {
            Some((event, value, ready)) => (event, value, Box::into_raw(Box::new(ready)).cast()),
            None => (std::ptr::null_mut(), 0, std::ptr::null_mut()),
        };
        // SAFETY: `self.0` and events are valid for the duration of the committed command buffer.
        let outcome = unsafe {
            pvg_own_show_direct(
                self.0,
                wait_event,
                wait_value,
                event,
                signal_value,
                (!raw_ready.is_null()).then_some(ready as extern "C" fn(*mut c_void)),
                raw_ready,
                done,
                raw_done,
            )
        };
        if outcome == 0 {
            return Showing::Committed;
        }
        // SAFETY: nothing was committed, so neither box was handed on.
        unsafe {
            if !raw_ready.is_null() {
                drop(Box::from_raw(raw_ready.cast::<Ready>()));
            }
            drop(Box::from_raw(raw_done.cast::<Done>()));
        }
        if outcome == 3 { Showing::Failed } else { Showing::Refused }
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        // SAFETY: the hold is this value's own.
        unsafe { pvg_own_release(self.0) };
    }
}
