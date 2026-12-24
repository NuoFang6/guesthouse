//! This PC's clipboard, behind an interface so that no test touches the real one.

use std::thread;
use std::time::Duration;

use guesthouse_clipboard_core::MOST_CLIPBOARD_TEXT;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
    OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use windows::core::w;

use crate::window::is_minimized;

/// CF_UNICODETEXT.
const UNICODE_TEXT: u32 = 13;
/// How often the clipboard is tried while another program has it open, and the pause in between. The window
/// waits for it.
const TRIES: u32 = 5;
const BETWEEN_TRIES: Duration = Duration::from_millis(10);

/// What is on the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Read {
    Text(String),
    /// Something else than text, or nothing.
    Nothing,
    /// The program that put it there says it's for no history and no other device, as a password manager does.
    Secret,
    TooLong,
    /// Another program has the clipboard open.
    Busy,
}

pub(crate) trait PcClipboard {
    /// Whether the guest's window is the one that the person works in.
    fn in_front(&self) -> bool;
    /// Another number each time something is copied.
    fn sequence(&self) -> u32;
    fn read(&mut self) -> Read;
    /// Puts text there in place of all that is there. Whether it did.
    fn write(&mut self, text: &str) -> bool;
}

/// The real one, for a window.
pub(crate) struct WindowClipboard {
    window: HWND,
    /// The formats that say by being there that nothing should watch or keep what is copied.
    marks: [u32; 2],
    /// Those that say it by a number in them, which is 0.
    permissions: [u32; 2],
}

impl WindowClipboard {
    pub(crate) fn new(window: HWND) -> Self {
        // SAFETY: names that end in a zero. The same name has the same number in every program.
        unsafe {
            Self {
                window,
                // The first is Windows' own, and the second an older one that password managers set too.
                marks: [
                    RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")),
                    RegisterClipboardFormatW(w!("Clipboard Viewer Ignore")),
                ],
                permissions: [
                    RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
                    RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
                ],
            }
        }
    }

    fn open(&self) -> Option<Open> {
        for tried in 0..TRIES {
            if tried > 0 {
                thread::sleep(BETWEEN_TRIES);
            }
            // SAFETY: the window is this thread's. `Open` closes it.
            if unsafe { OpenClipboard(Some(self.window)) }.is_ok() {
                return Some(Open);
            }
        }
        None
    }
}

/// The clipboard, open to this program until dropped.
struct Open;

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: this program has the clipboard open.
        let _ = unsafe { CloseClipboard() };
    }
}

impl Open {
    /// Whether there is something in this format. A format that has no number, as Windows refused it one, may
    /// be there for all this knows.
    fn has(&self, format: u32) -> bool {
        // SAFETY: a plain question.
        format == 0 || unsafe { IsClipboardFormatAvailable(format) }.is_ok()
    }

    /// The first `most` bytes at most of what is there in this format, and how many there are.
    fn get(&self, format: u32, most: usize) -> Option<(Vec<u8>, usize)> {
        // SAFETY: the clipboard is open, so what it gives stays until it's closed. It's read only while locked,
        // and no further than its size.
        unsafe {
            let memory = HGLOBAL(GetClipboardData(format).ok()?.0);
            let size = GlobalSize(memory);
            let start = GlobalLock(memory).cast::<u8>();
            if start.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(start, size.min(most)).to_vec();
            let _ = GlobalUnlock(memory);
            Some((bytes, size))
        }
    }
}

impl PcClipboard for WindowClipboard {
    fn in_front(&self) -> bool {
        // SAFETY: a plain question.
        unsafe { GetForegroundWindow() == self.window && !is_minimized(self.window) }
    }

    fn sequence(&self) -> u32 {
        // SAFETY: a plain question.
        unsafe { GetClipboardSequenceNumber() }
    }

    fn read(&mut self) -> Read {
        let Some(open) = self.open() else { return Read::Busy };
        let is_marked = self.marks.iter().any(|mark| open.has(*mark));
        let is_forbidden = |format: &u32| {
            open.has(*format) && !open.get(*format, 4).is_some_and(|(number, _)| allows(&number))
        };
        if is_marked || self.permissions.iter().any(is_forbidden) {
            return Read::Secret;
        }
        // A character is never fewer bytes in the guest's UTF-8 than units here, and a unit is two bytes.
        let most = 2 * (MOST_CLIPBOARD_TEXT + 1);
        match open.get(UNICODE_TEXT, most) {
            Some((bytes, size)) => text(&bytes, size > most),
            None => Read::Nothing,
        }
    }

    fn write(&mut self, text: &str) -> bool {
        let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let Some(_open) = self.open() else { return false };
        // SAFETY: the clipboard is open. The memory is written only while locked, and no further than was
        // allocated. Once it's set it is Windows'.
        unsafe {
            let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2) else { return false };
            let start = GlobalLock(memory).cast::<u16>();
            if !start.is_null() {
                start.copy_from_nonoverlapping(units.as_ptr(), units.len());
                let _ = GlobalUnlock(memory);
                if EmptyClipboard().is_ok() && SetClipboardData(UNICODE_TEXT, Some(HANDLE(memory.0))).is_ok()
                {
                    return true;
                }
            }
            let _ = GlobalFree(Some(memory));
            false
        }
    }
}

/// Whether the number in a format that permits something does. One that is cut short doesn't.
pub(super) fn allows(number: &[u8]) -> bool {
    number.first_chunk::<4>().is_some_and(|number| u32::from_le_bytes(*number) != 0)
}

/// The text up to its zero, in what may be only the first part of it.
pub(super) fn text(bytes: &[u8], is_cut: bool) -> Read {
    let mut units: Vec<u16> = bytes.as_chunks().0.iter().map(|unit| u16::from_le_bytes(*unit)).collect();
    match units.iter().position(|unit| *unit == 0) {
        Some(end) => units.truncate(end),
        None if is_cut => return Read::TooLong,
        None => {}
    }
    if units.is_empty() { Read::Nothing } else { Read::Text(String::from_utf16_lossy(&units)) }
}
