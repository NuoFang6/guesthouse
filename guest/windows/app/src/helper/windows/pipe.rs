//! The pipe to the service, opened with only the rights the service gives users and only for the
//! service to know who this is, not to act as this user. It is opened for overlapped reads and
//! writes, as one thread waits to read while others write, which on a handle opened for plain ones
//! would wait for the read.

use super::sid_text;
use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_NOT_CONNECTED,
    ERROR_SUCCESS, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
use windows_sys::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, OPEN_EXISTING, ReadFile, WriteFile};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
use windows_sys::Win32::System::Threading::CreateEventW;

/// FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE
const ACCESS: u32 = 0x0012_0083;
/// FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION
const FLAGS: u32 = 0x4000_0000 | 0x0010_0000 | 0x0001_0000;
/// How long it waits for an instance of a busy pipe.
const BUSY_WAIT: Duration = Duration::from_secs(2);

/// The handle, which the commands' threads write on while the serving thread reads.
#[derive(Clone, Copy)]
struct Handle(HANDLE);
// SAFETY: a kernel handle isn't tied to the thread that made it.
unsafe impl Send for Handle {}
// SAFETY: as above; overlapped reads and writes may be made from several threads at once.
unsafe impl Sync for Handle {}

pub struct SessionPipe {
    handle: Handle,
    /// Whether the handle is still open: writes are made one at a time under it, and the pipe is
    /// closed under it, so none is made on a handle closed.
    open: Mutex<bool>,
    /// Set by the first close, which alone closes the handle.
    closing: AtomicBool,
}

impl SessionPipe {
    /// The pipe at `path`, once its owner is shown to be `owner`; nothing otherwise.
    pub fn open(path: &str, owner: &str) -> Option<Self> {
        Self::open_within(path, owner, BUSY_WAIT)
    }

    /// As [`open`](Self::open), waiting up to `wait` for an instance while others have them all.
    pub fn open_within(path: &str, owner: &str, wait: Duration) -> Option<Self> {
        let name: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let create = || {
            // SAFETY: the name ends with a nul; the rest are plain values.
            unsafe {
                CreateFileW(
                    name.as_ptr(),
                    ACCESS,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FLAGS,
                    std::ptr::null_mut(),
                )
            }
        };
        let until = Instant::now() + wait;
        let mut handle = create();
        // SAFETY: reads the calling thread's last error.
        while handle == INVALID_HANDLE_VALUE && unsafe { GetLastError() } == ERROR_PIPE_BUSY {
            let left = until.saturating_duration_since(Instant::now()).as_millis();
            // 0 would be for the pipe's own default. Another client can take the instance this saw.
            let left = u32::try_from(left).unwrap_or(u32::MAX - 1);
            // SAFETY: the name ends with a nul.
            if left == 0 || unsafe { WaitNamedPipeW(name.as_ptr(), left) } == 0 {
                return None;
            }
            handle = create();
        }
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let pipe = Self { handle: Handle(handle), open: Mutex::new(true), closing: AtomicBool::new(false) };
        if owner_of(handle).as_deref() != Some(owner) {
            pipe.close();
            return None;
        }
        Some(pipe)
    }

    /// Reads what has come, waiting for some: 0 once the service's end has gone.
    pub fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let length = buffer.len().min(u32::MAX as usize) as u32;
        let read = overlapped(self.handle.0, |overlapped| {
            // SAFETY: the buffer and OVERLAPPED outlive the read, which `overlapped` waits for.
            unsafe { ReadFile(self.handle.0, buffer.as_mut_ptr(), length, std::ptr::null_mut(), overlapped) }
        });
        match read {
            Ok(count) => Ok(count as usize),
            Err(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => Ok(0),
            Err(error) => Err(io::Error::from_raw_os_error(error as i32)),
        }
    }

    /// Sends a line, whole, after any other being sent: false when it couldn't be, as when the pipe
    /// is closed or the service's end gone.
    pub fn send(&self, line: &str) -> bool {
        let mut bytes = line.as_bytes().to_vec();
        bytes.push(b'\n');
        let Ok(open) = self.open.lock() else { return false };
        if !*open {
            return false;
        }
        let mut at = 0;
        while at < bytes.len() {
            let piece = &bytes[at..];
            let length = piece.len().min(u32::MAX as usize) as u32;
            let written = overlapped(self.handle.0, |overlapped| {
                // SAFETY: the bytes and OVERLAPPED outlive the write, which `overlapped` waits for.
                unsafe { WriteFile(self.handle.0, piece.as_ptr(), length, std::ptr::null_mut(), overlapped) }
            });
            match written {
                Ok(0) | Err(_) => return false,
                Ok(count) => at += count as usize,
            }
        }
        true
    }

    /// Closes the pipe, ending what was being read or written on it, so a command's thread that
    /// answers after it has nothing to say it on.
    pub fn close(&self) {
        if self.closing.swap(true, Ordering::SeqCst) {
            return;
        }
        // SAFETY: the handle stays open until below, and this ends this process's reads and writes
        // on it alone.
        unsafe { CancelIoEx(self.handle.0, std::ptr::null()) };
        let mut open = self.open.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // SAFETY: opened in `open` and closed here once.
        unsafe { CloseHandle(self.handle.0) };
        *open = false;
    }
}

impl Drop for SessionPipe {
    fn drop(&mut self) {
        self.close();
    }
}

/// Starts a read or write with an OVERLAPPED of its own and waits for it: what it moved, or the error.
fn overlapped(handle: HANDLE, start: impl FnOnce(*mut OVERLAPPED) -> i32) -> Result<u32, u32> {
    // SAFETY: an unnamed manual-reset event with default security.
    let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if event.is_null() {
        // SAFETY: reads the calling thread's last error.
        return Err(unsafe { GetLastError() });
    }
    // SAFETY: OVERLAPPED is plain data, and all of it zero is its empty state.
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.hEvent = event;
    let done = start(&mut overlapped);
    // SAFETY: reads the calling thread's last error.
    let error = unsafe { GetLastError() };
    let result = if done == 0 && error != ERROR_IO_PENDING {
        Err(error)
    } else {
        let mut count = 0u32;
        // SAFETY: waits for the operation just started with this OVERLAPPED.
        if unsafe { GetOverlappedResult(handle, &overlapped, &mut count, 1) } == 0 {
            // SAFETY: as above.
            Err(unsafe { GetLastError() })
        } else {
            Ok(count)
        }
    };
    // SAFETY: made above and closed once, after the operation has ended.
    unsafe { CloseHandle(event) };
    result
}

/// The account that owns the pipe, as `S-1-5-...`.
fn owner_of(handle: HANDLE) -> Option<String> {
    let mut owner: PSID = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: the handle is open; owner and descriptor are written by the call, and the owner
    // points into the descriptor, which is freed below.
    let asked = unsafe {
        GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if asked != ERROR_SUCCESS {
        return None;
    }
    let sid = if owner.is_null() { None } else { sid_text(owner) };
    // SAFETY: Windows allocated it with LocalAlloc.
    unsafe { LocalFree(descriptor) };
    sid
}
