// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Safe wrapper over the `rmframes` C shim (`pvg_export_*`) for IOSurface slot publishing.

use super::Copied;
use crate::display::Glyph;
use crate::own;
use std::ffi::{CString, c_char, c_void};

const ERROR_ROOM: usize = 256;

unsafe extern "C" {
    fn pvg_export_open(name: *const c_char, error: *mut c_char, room: usize) -> *mut c_void;
    fn pvg_export_resize(
        export: *mut c_void,
        metal: *mut c_void,
        usage: u64,
        width: u32,
        height: u32,
        format: u32,
    ) -> u32;
    fn pvg_export_acquire(export: *mut c_void, slot: *mut i32, generation: *mut u32) -> *mut c_void;
    fn pvg_export_check_direct(
        export: *mut c_void,
        surface: *mut c_void,
        width: u32,
        height: u32,
        format: u32,
    ) -> i32;
    fn pvg_export_register_direct(export: *mut c_void, surface: *mut c_void, mapping_id: u32) -> i32;
    fn pvg_export_forget_direct(export: *mut c_void, mapping_id: u32);
    fn pvg_export_acquire_direct(export: *mut c_void, slot: i32, generation: *mut u32) -> bool;
    fn pvg_export_publish(export: *mut c_void, slot: i32, generation: u32);
    fn pvg_export_shared_event(export: *mut c_void, signal_value: *mut u64) -> *mut c_void;
    fn pvg_export_publish_gpu(
        export: *mut c_void,
        slot: i32,
        generation: u32,
        host_time: u64,
        signal_value: u64,
    ) -> u64;
    fn pvg_export_complete_gpu(
        export: *mut c_void,
        slot: i32,
        generation: u32,
        host_time: u64,
        sequence: u64,
        completed: bool,
    );
    fn pvg_mach_time_now() -> u64;
    fn pvg_export_cancel(export: *mut c_void, slot: i32, generation: u32);
    fn pvg_export_cursor_glyph(
        export: *mut c_void,
        pixels: *const u8,
        width: u32,
        height: u32,
        hot_x: u32,
        hot_y: u32,
    );
    fn pvg_export_cursor_state(export: *mut c_void, x: i32, y: i32, shown: bool);
    fn pvg_export_counts(export: *mut c_void, sent: *mut u64, dropped: *mut u64);
    pub(super) fn pvg_export_readers(export: *mut c_void) -> u32;
    pub(super) fn pvg_export_defer(export: *mut c_void);
    fn pvg_export_copy_slot(
        export: *mut c_void,
        slot: i32,
        pixels: *mut u8,
        room: usize,
        width: *mut u32,
        height: *mut u32,
        bytes_per_pixel: *mut u32,
    ) -> bool;
    pub(super) fn pvg_export_fill_slot(
        export: *mut c_void,
        slot: i32,
        pixels: *const u8,
        width: u32,
        height: u32,
    ) -> bool;
    fn pvg_export_close(export: *mut c_void);
}

pub(super) enum DirectCheck {
    Ready(i32),
    NeedsRegister,
    Incompatible,
}

/// The bootstrap name, checked in, and the slots behind it.
pub struct Publisher(pub(super) *mut c_void);

// SAFETY: the shim's calls other than open are made from the export's thread only, except
// `publish` and `cancel` from completion handlers which only enqueue/update atomics in rmframes;
// `Drop` runs only after all `Arc<Publisher>` clones have dropped.
unsafe impl Send for Publisher {}
unsafe impl Sync for Publisher {}

/// A slot that is the export's to draw into until it is published or cancelled.
pub(super) struct Slot {
    pub(super) index: i32,
    pub(super) generation: u32,
    pub(super) texture: *mut c_void,
}

impl Publisher {
    /// Checks in `name`. Fails if another process has it, so a second VM can't take a first
    /// one's screen.
    pub fn open(name: &str) -> Result<Self, String> {
        let name = CString::new(name).map_err(|_| "a frame name can't hold a zero byte".to_owned())?;
        let mut error = [0 as c_char; ERROR_ROOM];
        // SAFETY: the name ends in a zero, and the error buffer is as long as it says.
        let export = unsafe { pvg_export_open(name.as_ptr(), error.as_mut_ptr(), ERROR_ROOM) };
        if export.is_null() {
            // SAFETY: the shim wrote a string that ends in a zero into the buffer.
            let why = unsafe { std::ffi::CStr::from_ptr(error.as_ptr()) };
            return Err(format!("no frame export: {}", why.to_string_lossy()));
        }
        Ok(Self(export))
    }

    /// New slots of this size and format on `metal`, the display's own device or the default
    /// one, whose textures allow `usage`. Returns how many there are.
    ///
    /// # Safety
    ///
    /// `metal` is a live `MTLDevice`.
    pub(super) unsafe fn resize(
        &self,
        metal: *mut c_void,
        usage: u64,
        width: u32,
        height: u32,
        format: u32,
    ) -> u32 {
        // SAFETY: the publisher is live, and the caller vouches for the device.
        unsafe { pvg_export_resize(self.0, metal, usage, width, height, format) }
    }

    pub(super) fn acquire(&self) -> Option<Slot> {
        let (mut index, mut generation) = (0, 0);
        // SAFETY: the publisher is live, and both numbers are the call's to write.
        let texture = unsafe { pvg_export_acquire(self.0, &raw mut index, &raw mut generation) };
        (!texture.is_null()).then_some(Slot { index, generation, texture })
    }

    pub(super) fn check_direct(
        &self,
        surface: &own::IoSurface,
        width: u32,
        height: u32,
        format: u32,
    ) -> DirectCheck {
        // SAFETY: both publisher and `surface` are live.
        let rc = unsafe { pvg_export_check_direct(self.0, surface.as_ptr(), width, height, format) };
        if rc >= 0 {
            DirectCheck::Ready(rc)
        } else if rc == -2 {
            DirectCheck::NeedsRegister
        } else {
            DirectCheck::Incompatible
        }
    }

    pub(super) fn register_direct(&self, surface: &own::IoSurface, mapping_id: u32) -> Option<i32> {
        // SAFETY: both publisher and `surface` are live; caller has drained all in-flight exports.
        let rc = unsafe { pvg_export_register_direct(self.0, surface.as_ptr(), mapping_id) };
        (rc >= 0).then_some(rc)
    }

    pub(super) fn forget_direct(&self, mapping_id: u32) {
        // SAFETY: publisher is live.
        unsafe { pvg_export_forget_direct(self.0, mapping_id) };
    }

    pub(super) fn acquire_direct(&self, slot: i32) -> Option<u32> {
        let mut generation = 0u32;
        // SAFETY: publisher is live and `generation` is writable.
        unsafe { pvg_export_acquire_direct(self.0, slot, &raw mut generation) }.then_some(generation)
    }

    pub(super) fn publish_slot(&self, index: i32, generation: u32) {
        // SAFETY: the publisher is live, and the slot was handed out by it.
        unsafe { pvg_export_publish(self.0, index, generation) };
    }

    pub(super) fn next_gpu_event(&self) -> Option<(*mut c_void, u64)> {
        let mut signal = 0u64;
        // SAFETY: the publisher is live and owns the shared event while alive.
        let event = unsafe { pvg_export_shared_event(self.0, &raw mut signal) };
        (!event.is_null() && signal > 0).then_some((event, signal))
    }

    pub(super) fn publish_gpu(&self, index: i32, generation: u32, host_time: u64, signal_value: u64) -> u64 {
        // SAFETY: the publisher is live, and the slot was handed out by it.
        unsafe { pvg_export_publish_gpu(self.0, index, generation, host_time, signal_value) }
    }

    pub(super) fn complete_gpu(
        &self,
        index: i32,
        generation: u32,
        host_time: u64,
        sequence: u64,
        completed: bool,
    ) {
        // SAFETY: the publisher is live, and the slot was handed out by it.
        unsafe { pvg_export_complete_gpu(self.0, index, generation, host_time, sequence, completed) };
    }

    pub(super) fn now() -> u64 {
        // SAFETY: side-effect-free kernel timestamp read.
        unsafe { pvg_mach_time_now() }
    }

    pub(super) fn cancel_slot(&self, index: i32, generation: u32) {
        // SAFETY: as above.
        unsafe { pvg_export_cancel(self.0, index, generation) };
    }

    pub(super) fn cancel(&self, slot: Slot) {
        self.cancel_slot(slot.index, slot.generation);
    }

    pub(super) fn set_cursor_glyph(&self, glyph: &Glyph) {
        if glyph.pixels.len() != glyph.width as usize * glyph.height as usize * 4 {
            return;
        }
        // SAFETY: the publisher is live and `glyph.pixels` covers width * height * 4 bytes.
        unsafe {
            pvg_export_cursor_glyph(
                self.0,
                glyph.pixels.as_ptr(),
                glyph.width,
                glyph.height,
                glyph.hot_x,
                glyph.hot_y,
            );
        }
    }

    pub(super) fn set_cursor_state(&self, x: i32, y: i32, shown: bool) {
        // SAFETY: the publisher is live.
        unsafe { pvg_export_cursor_state(self.0, x, y, shown) };
    }

    /// The slot's picture, copied out.
    pub(super) fn copy_slot(&self, index: i32, width: u32, height: u32) -> Copied {
        // Room for an RGhA slot's eight bytes a pixel; a BGRA slot's copy is cut to its four.
        let mut pixels = vec![0u8; width as usize * height as usize * 8];
        let (mut wide, mut high, mut bytes) = (0, 0, 0);
        // SAFETY: the publisher is live, the buffer is as long as it says, and the three numbers
        // are the call's to write.
        let copied = unsafe {
            pvg_export_copy_slot(
                self.0,
                index,
                pixels.as_mut_ptr(),
                pixels.len(),
                &raw mut wide,
                &raw mut high,
                &raw mut bytes,
            )
        };
        pixels.truncate(width as usize * height as usize * bytes as usize);
        (copied && (wide, high) == (width, height)).then_some((wide, high, pixels))
    }

    /// Frame messages sent to readers, those a reader's queue had no room for, and how many
    /// readers there are.
    pub(super) fn counts(&self) -> (u64, u64, u32) {
        let (mut sent, mut dropped) = (0, 0);
        // SAFETY: the publisher is live, and both numbers are the call's to write.
        let readers = unsafe {
            pvg_export_counts(self.0, &raw mut sent, &raw mut dropped);
            pvg_export_readers(self.0)
        };
        (sent, dropped, readers)
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        // SAFETY: the publisher is live and is not used again.
        unsafe { pvg_export_close(self.0) };
    }
}
