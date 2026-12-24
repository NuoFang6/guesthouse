// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Windows' counterpart of a `SOCK_SEQPACKET` socket between two programs of one user: a named pipe that
//! keeps its messages apart.
//!
//! For whoever starts the two programs:
//! - Give the pipe a new random name each time, as `guesthouse_hcs::serial::pipe_tag` makes them. Any program
//!   may make a pipe of a name that it knows, and then the two don't get together.
//! - Start the one that serves it first, and the other one once the pipe is there. Looking for it, as with
//!   `Path::exists`, does no harm.

mod access;
#[cfg(test)]
mod strangers;
#[cfg(test)]
mod tests;

use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    DUPLICATE_HANDLE_OPTIONS, DuplicateHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_MORE_DATA,
    ERROR_NO_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED,
    HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WIN32_ERROR,
};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{
    FILE_ACCESS_RIGHTS, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_ANONYMOUS, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_WAIT, PeekNamedPipe, SetNamedPipeHandleState,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, INFINITE, TerminateProcess, WaitForSingleObject,
};
use windows::core::HSTRING;

pub use self::access::Container;
use self::access::{Access, CLIENT, is_own};

/// What waits for the other end each way, a third of a second of sound. More than that is lost.
const ROOM: u32 = 64 * 1024;
/// How often it's looked whether the other end is still there, where nothing waits for it.
const LOOK: Duration = Duration::from_millis(200);
/// Somebody who only looked for the pipe may be there still, and then it takes a moment until there is room
/// for the next.
const BUSY_PATIENCE: Duration = Duration::from_secs(2);

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

fn code(error: &windows::core::Error) -> Option<WIN32_ERROR> {
    WIN32_ERROR::from_error(error)
}

/// One end. Each packet arrives whole or not at all.
pub struct PacketPipe {
    pipe: OwnedHandle,
    /// Signaled when a packet has been sent, and one when one was received, so that each way has its own.
    sent: Mutex<OwnedHandle>,
    received: Mutex<OwnedHandle>,
}

impl PacketPipe {
    /// Makes the pipe with this full name, `\\.\pipe\...`, for one client, which is a program of this user.
    /// Fails if there is one already.
    pub fn serve(name: &Path) -> io::Result<Self> {
        Self::serve_for(name, None)
    }

    /// [`Self::serve`], also for a program of this user in that container.
    pub fn serve_for(name: &Path, container: Option<&Container>) -> io::Result<Self> {
        let access = Access::new(container)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: access.0.0,
            bInheritHandle: false.into(),
        };
        // SAFETY: the name ends in a zero, and it and the attributes live through the call.
        let pipe = unsafe {
            CreateNamedPipeW(
                &HSTRING::from(name),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                ROOM,
                ROOM,
                0,
                Some(&raw const attributes),
            )
        };
        if pipe == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a new handle that nothing else owns.
        Self::over(unsafe { OwnedHandle::from_raw_handle(pipe.0) })
    }

    /// Opens the pipe that another program made with [`Self::serve`]. One made by anybody else is let go with
    /// nothing said or heard.
    pub fn connect(name: &Path) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        // Whoever serves it learns nothing of us that it could use.
        let nothing = SECURITY_ANONYMOUS.0;
        options.access_mode(CLIENT).custom_flags(FILE_FLAG_OVERLAPPED.0).security_qos_flags(nothing);
        let is_busy = |error: &io::Error| error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32);
        let started = Instant::now();
        let pipe: OwnedHandle = loop {
            match options.open(name) {
                Err(error) if is_busy(&error) && started.elapsed() < BUSY_PATIENCE => {
                    thread::sleep(Duration::from_millis(5));
                }
                opened => break opened?.into(),
            }
        };
        if !is_own(raw(&pipe))? {
            let why = "a contained program or another user's made this pipe, so it was let go";
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
        }
        let mode = PIPE_READMODE_MESSAGE;
        // SAFETY: our own pipe, and the mode lives through the call.
        unsafe { SetNamedPipeHandleState(raw(&pipe), Some(&raw const mode), None, None)? };
        Self::over(pipe)
    }

    fn over(pipe: OwnedHandle) -> io::Result<Self> {
        let event = || -> io::Result<_> {
            // SAFETY: no attributes and no name. The new handle is owned at once.
            Ok(Mutex::new(unsafe { OwnedHandle::from_raw_handle(CreateEventW(None, true, false, None)?.0) }))
        };
        Ok(Self { pipe, sent: event()?, received: event()? })
    }

    /// The served end once more, for a program that is to read the packets in this one's place and can't send any.
    pub fn for_a_reader(&self) -> io::Result<OwnedHandle> {
        self.once_more(FILE_GENERIC_READ)
    }

    /// The same for a program that answers too.
    pub fn for_a_helper(&self) -> io::Result<OwnedHandle> {
        self.once_more(FILE_GENERIC_READ | FILE_GENERIC_WRITE)
    }

    fn once_more(&self, rights: FILE_ACCESS_RIGHTS) -> io::Result<OwnedHandle> {
        let mut copy = HANDLE::default();
        // SAFETY: our own pipe, a pseudo-handle that needs no closing, and a place for the copy, which is owned at
        // once.
        unsafe {
            let this = GetCurrentProcess();
            let (rights, options) = (rights.0, DUPLICATE_HANDLE_OPTIONS(0));
            DuplicateHandle(this, raw(&self.pipe), this, &raw mut copy, rights, false, options)?;
            Ok(OwnedHandle::from_raw_handle(copy.0))
        }
    }

    /// The end that was made by [`Self::for_a_reader`] or [`Self::for_a_helper`], in the program that it was handed to.
    pub fn handed_down(pipe: OwnedHandle) -> io::Result<Self> {
        Self::over(pipe)
    }

    /// How many bytes have come and weren't read, in all packets together. An error is the other end's end.
    pub fn waiting(&self) -> io::Result<usize> {
        let mut waiting = 0;
        // SAFETY: our own pipe, and a place for the number. Nothing is read.
        unsafe { PeekNamedPipe(raw(&self.pipe), None, 0, None, Some(&raw mut waiting), None)? };
        Ok(waiting as usize)
    }

    /// Drops what has come and wasn't read, without a look at it.
    pub fn forget(&self) -> io::Result<()> {
        let mut unseen = [0; 4096];
        // Whoever sends without end isn't followed for ever.
        for _ in 0..2 * ROOM as usize / unseen.len() {
            match self.receive(&mut unseen, Some(Duration::ZERO)) {
                Ok(Some(1..)) => {}
                // The rest of a longer one comes with the next.
                Err(error) if error.raw_os_error() == Some(ERROR_MORE_DATA.0 as i32) => {}
                other => return other.map(|_| ()),
            }
        }
        Ok(())
    }

    /// Ends this whole process with `code` once the other end has gone and `patience` is over, whatever its threads
    /// wait for by then. For a program that nothing else may end, and that calls what may never return.
    pub fn end_with_it(self: &Arc<Self>, patience: Duration, code: u32) -> io::Result<()> {
        let pipe = Arc::clone(self);
        let watches = move || {
            while pipe.waiting().is_ok() {
                thread::sleep(LOOK);
            }
            thread::sleep(patience);
            // SAFETY: the pseudo-handle needs no closing. Nothing here holds anything that outlives the process.
            let _ = unsafe { TerminateProcess(GetCurrentProcess(), code) };
        };
        thread::Builder::new().name("end".into()).spawn(watches).map(|_| ())
    }

    /// Makes one request and sees it to its end, which is after `patience` at the latest. Returns how much
    /// it moved, or `None` if it didn't.
    fn request(
        &self,
        event: &Mutex<OwnedHandle>,
        patience: Option<Duration>,
        make: impl FnOnce(HANDLE, *mut OVERLAPPED) -> windows::core::Result<()>,
    ) -> windows::core::Result<Option<usize>> {
        let event = event.lock().unwrap_or_else(PoisonError::into_inner);
        let mut overlapped = OVERLAPPED { hEvent: raw(&event), ..Default::default() };
        let overlapped = &raw mut overlapped;
        let pipe = raw(&self.pipe);
        match make(pipe, overlapped) {
            Err(error) if code(&error) == Some(ERROR_IO_PENDING) => {
                // Rounded up, or it would end before its time.
                let patience = patience.map_or(INFINITE, |time| time.as_nanos().div_ceil(1_000_000) as u32);
                // SAFETY: our own event, pipe and request.
                unsafe {
                    if WaitForSingleObject(raw(&event), patience) != WAIT_OBJECT_0 {
                        // This fails if it has just come to its end by itself.
                        let _ = CancelIoEx(pipe, Some(overlapped));
                    }
                }
            }
            made => made?,
        }
        let mut moved = 0;
        // SAFETY: the request was made with this structure. Windows is done with it, and with the packet,
        // once this returns.
        match unsafe { GetOverlappedResult(pipe, overlapped, &raw mut moved, true) } {
            Err(error) if code(&error) == Some(ERROR_OPERATION_ABORTED) => Ok(None),
            done => done.map(|()| Some(moved as usize)),
        }
    }

    /// Waits for a client, and says whether one came in time.
    pub fn accept(&self, patience: Duration) -> io::Result<bool> {
        let connected = self.request(&self.received, Some(patience), |pipe, overlapped| {
            // SAFETY: `request` sees it to its end before the structure goes.
            unsafe { ConnectNamedPipe(pipe, Some(overlapped)) }
        });
        match connected {
            // One was faster than this, or has even gone again, which the first read then says.
            Err(error) if matches!(code(&error), Some(ERROR_PIPE_CONNECTED | ERROR_NO_DATA)) => Ok(true),
            connected => Ok(connected?.is_some()),
        }
    }

    /// Lets go of the client, also of one that has left by itself, so that [`Self::accept`] finds the next.
    pub fn let_go(&self) -> io::Result<()> {
        // SAFETY: our own pipe.
        unsafe { DisconnectNamedPipe(raw(&self.pipe))? };
        Ok(())
    }

    /// Sends a packet if there is room for it at once, and says whether there was.
    pub fn send(&self, packet: &[u8]) -> io::Result<bool> {
        self.send_within(packet, Duration::ZERO)
    }

    /// The same for a packet that may wait this long for room.
    pub fn send_within(&self, packet: &[u8], patience: Duration) -> io::Result<bool> {
        let sent = self.request(&self.sent, Some(patience), |pipe, overlapped| {
            // SAFETY: `request` sees it to its end before the structure and the packet go.
            unsafe { WriteFile(pipe, Some(packet), None, Some(overlapped)) }
        })?;
        Ok(sent.is_some())
    }

    /// The next packet, or `None` when there was none for this long. An empty one is the other end's end.
    pub fn receive(&self, packet: &mut [u8], patience: Option<Duration>) -> io::Result<Option<usize>> {
        let received = self.request(&self.received, patience, |pipe, overlapped| {
            // SAFETY: `request` sees it to its end before the structure and the packet go.
            unsafe { ReadFile(pipe, Some(packet), None, Some(overlapped)) }
        });
        match received {
            Err(error) if matches!(code(&error), Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED)) => {
                Ok(Some(0))
            }
            received => Ok(received?),
        }
    }
}
