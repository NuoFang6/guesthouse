//! Windows' events, and waiting for several of them.

use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::null;
use std::time::Instant;

use windows_sys::Win32::Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};

/// The most that [`wait_for_any`] takes.
pub const MOST_WAITED_FOR: usize = 64;

/// Stays signaled until that is taken back.
pub struct Event(OwnedHandle);

impl Event {
    pub fn new() -> io::Result<Self> {
        // SAFETY: no attributes and no name. Manual reset, not signaled.
        let raw = unsafe { CreateEventW(null(), 1, 0, null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a new handle that nothing else owns.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(raw) }))
    }

    pub fn signal(&self) {
        // SAFETY: our own live event.
        unsafe { SetEvent(self.0.as_raw_handle()) };
    }

    /// Whether it was signaled, and take that back. What it was for is to be looked at after this.
    pub fn take(&self) -> bool {
        // SAFETY: our own live event.
        self.is_signaled() && unsafe { ResetEvent(self.0.as_raw_handle()) } != 0
    }

    pub fn is_signaled(&self) -> bool {
        // SAFETY: our own live event.
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) == WAIT_OBJECT_0 }
    }

    pub fn handle(&self) -> BorrowedHandle<'_> {
        self.0.as_handle()
    }
}

/// Until one of the events is signaled, or until then. An error is no reason to try again at once.
pub fn wait_for_any<'a>(events: impl Iterator<Item = &'a Event>, until: Option<Instant>) -> io::Result<()> {
    let handles: Vec<HANDLE> = events.map(|event| event.0.as_raw_handle()).take(MOST_WAITED_FOR).collect();
    // Rounded up, so that a short wait isn't a busy one.
    let left = until.map(|until| until.saturating_duration_since(Instant::now()).as_micros().div_ceil(1000));
    let left = left.map_or(INFINITE, |left| left.min(u128::from(INFINITE - 1)) as u32);
    // SAFETY: at most 64 handles of live events, which the caller keeps.
    let got = unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, left) };
    if got == WAIT_FAILED { Err(io::Error::last_os_error()) } else { Ok(()) }
}
