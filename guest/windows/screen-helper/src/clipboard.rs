//! Sets plain Unicode text on the active desktop's Windows clipboard (`CF_UNICODETEXT`).
//! Called on the `serve` thread after `system::follow_input_desktop()` so the clipboard belongs to
//! the user's current interactive desktop. Never logs the clipboard contents.

use std::ptr;
use std::time::Duration;

use windows_sys::Win32::Foundation::GlobalFree;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};

const CF_UNICODETEXT: u32 = 13;
const OPEN_RETRIES: u32 = 10;
const OPEN_RETRY_WAIT: Duration = Duration::from_millis(10);

/// Replaces the Windows clipboard contents with `text` as `CF_UNICODETEXT`.
pub fn set_text(text: &str) -> Result<(), String> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len().checked_mul(size_of::<u16>()).ok_or("clipboard text too large")?;

    let mut opened = false;
    for attempt in 0..OPEN_RETRIES {
        // SAFETY: null HWND opens the clipboard for the current task without an owner window.
        if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
            opened = true;
            break;
        }
        if attempt + 1 < OPEN_RETRIES {
            std::thread::sleep(OPEN_RETRY_WAIT);
        }
    }
    if !opened {
        return Err(format!("OpenClipboard failed: {}", std::io::Error::last_os_error()));
    }

    let result = write_open_clipboard(&wide, byte_len);
    // SAFETY: clipboard was opened above and must always be closed.
    unsafe { CloseClipboard() };
    result
}

fn write_open_clipboard(wide: &[u16], byte_len: usize) -> Result<(), String> {
    // SAFETY: clipboard is currently open on this thread; memory is freed on error and handed to
    // Windows on `SetClipboardData` success.
    unsafe {
        if EmptyClipboard() == 0 {
            return Err(format!("EmptyClipboard failed: {}", std::io::Error::last_os_error()));
        }
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if hmem.is_null() {
            return Err(format!("GlobalAlloc failed: {}", std::io::Error::last_os_error()));
        }
        let dst = GlobalLock(hmem);
        if dst.is_null() {
            let err = std::io::Error::last_os_error();
            GlobalFree(hmem);
            return Err(format!("GlobalLock failed: {err}"));
        }
        ptr::copy_nonoverlapping(wide.as_ptr(), dst.cast::<u16>(), wide.len());
        GlobalUnlock(hmem);
        if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
            let err = std::io::Error::last_os_error();
            GlobalFree(hmem);
            return Err(format!("SetClipboardData failed: {err}"));
        }
    }
    Ok(())
}
