// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Named pipes for other programs of the same user, served without blocking.
//!
//! A pipe has as many instances as it can have clients. All of them are made at once and used again for one
//! client after the other, so there is never room for an instance of another process, which would get
//! clients that are ours.
//!
//! Windows has no pipe that is ready to be read. It takes a request to read and signals an event when that
//! is over. [`PipeEnd`] always has one under way, and so can be polled like a socket.

use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::ops::Range;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{NonNull, null, null_mut};

use windows_sys::Wdk::Storage::FileSystem::{
    FILE_PIPE_CLOSING_STATE, FILE_PIPE_LOCAL_INFORMATION, FilePipeLocalInformation, NtQueryInformationFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, IO_STATUS_BLOCK, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::core::BOOL;

use super::security::{Descriptor, own_container, own_user, wide};
use super::{RawObject, new_event, signal_event};

#[cfg(test)]
pub(crate) mod tests;

const PREFIX: &str = r"\\.\pipe\";
/// What Windows keeps for the other end each way, before a write has to wait for it.
const BUFFER: u32 = 64 * 1024;
/// The most one request moves.
const CHUNK: usize = 4096;

/// Everything for `user` and nothing for anybody else. The second part keeps out what runs as the user with
/// less trust, such as a browser's sandbox, which could otherwise read.
///
/// It asks for the trust every ordinary program has (`ME`), also when this one runs elevated. The user's
/// programs that aren't can then still reach the machine, so to elevate the VMM doesn't guard it from them.
///
/// In a `container` this process has little trust itself (`LW`), and can't ask for more than it has. The
/// container has to be let at the pipe too, or its own program could make only the first of the instances.
/// A browser's sandbox stays out all the same: Windows refuses a program of little trust what one single container
/// is let at, unless it's that container's own. That's as seen on Windows 11 (build 26300), in the tests.
fn access_text(user: &str, container: Option<&str>) -> String {
    match container {
        None => format!("O:{user}D:P(A;;FA;;;{user})S:(ML;;NWNR;;;ME)"),
        Some(container) => format!("O:{user}D:P(A;;FA;;;{user})(A;;FA;;;{container})S:(ML;;NWNR;;;LW)"),
    }
}

/// Make the pipe with this full name, `\\.\pipe\...`, for `clients` programs of this user at a time. Each of
/// the instances waits for one. Fails when anybody has the name already.
pub fn serve_pipe(name: &OsStr, clients: usize) -> io::Result<Vec<PipeEnd>> {
    serve(name, clients, BUFFER)
}

/// The same, but nothing that is written waits in the pipe: a write is over once the client has read all of it,
/// which [`PipeEnd::all_read`] and [`PipeEnd::hang_up`] tell.
pub fn serve_unbuffered_pipe(name: &OsStr, clients: usize) -> io::Result<Vec<PipeEnd>> {
    serve(name, clients, 0)
}

fn serve(name: &OsStr, clients: usize, kept: u32) -> io::Result<Vec<PipeEnd>> {
    let prefix = name.as_encoded_bytes().get(..PREFIX.len());
    if !prefix.is_some_and(|start| start.eq_ignore_ascii_case(PREFIX.as_bytes()))
        || name.len() == PREFIX.len()
    {
        let err = format!("'{}' is not the full name of a pipe, {PREFIX}...", name.display());
        return Err(io::Error::new(ErrorKind::InvalidInput, err));
    }
    let wide = wide(name)?;
    let access = Descriptor::from_text(&access_text(&own_user()?, own_container()?.as_deref()))?;
    let make = |index| {
        PipeEnd::new(&wide, &access, clients, kept, index == 0).map_err(|e| {
            let err = format!("make the pipe {}: {e} Another program may have its name.", name.display());
            io::Error::new(e.kind(), err)
        })
    };
    (0..clients).map(make).collect()
}

/// What Windows reads and writes while a request is under way. It stays where it is until that is over.
#[repr(C)]
struct Memory {
    overlapped: OVERLAPPED,
    data: [u8; CHUNK],
}

/// One request at a time, to connect, to read or to write.
struct Request {
    memory: NonNull<Memory>,
    /// Signaled when the request is over.
    event: OwnedHandle,
    under_way: bool,
}

// SAFETY: the memory is this request's own, and only `&mut self` leads to it.
unsafe impl Send for Request {}

impl Request {
    fn new() -> io::Result<Self> {
        let memory = Box::new(Memory { overlapped: OVERLAPPED::default(), data: [0; CHUNK] });
        Ok(Self { event: new_event()?, memory: NonNull::from(Box::leak(memory)), under_way: false })
    }

    /// Ready the memory for the next request. The last one must be over.
    fn next(&mut self) -> *mut OVERLAPPED {
        assert!(!self.under_way);
        let fresh = OVERLAPPED { hEvent: self.event.as_raw_handle().cast(), ..OVERLAPPED::default() };
        // SAFETY: our own memory, which nothing else uses between two requests.
        unsafe {
            let overlapped = &raw mut (*self.memory.as_ptr()).overlapped;
            overlapped.write(fresh);
            overlapped
        }
    }

    fn data(&mut self) -> *mut u8 {
        // SAFETY: our own memory. No reference to it is made.
        unsafe { (&raw mut (*self.memory.as_ptr()).data).cast() }
    }

    /// Take note of what Windows said to a request. An error means that there is none.
    fn started(&mut self, ok: BOOL) -> io::Result<()> {
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(err);
            }
        }
        self.under_way = true;
        Ok(())
    }

    /// How many bytes the last request moved, or `WouldBlock` while it is under way, unless it is to `wait`.
    fn result(&mut self, pipe: &OwnedHandle, wait: bool) -> io::Result<usize> {
        if !self.under_way {
            return Ok(0);
        }
        let mut moved = 0;
        // SAFETY: the request was made on this pipe with this structure, which is still in its place.
        let ok = unsafe {
            GetOverlappedResult(
                pipe.as_raw_handle().cast(),
                &raw const (*self.memory.as_ptr()).overlapped,
                &raw mut moved,
                wait.into(),
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_IO_INCOMPLETE as i32) {
                return Err(ErrorKind::WouldBlock.into());
            }
            self.under_way = false;
            return Err(err);
        }
        self.under_way = false;
        Ok(moved as usize)
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        // One that Windows may still write to is better lost than given to somebody else.
        if !self.under_way {
            // SAFETY: from a `Box`, and nothing uses it any more.
            drop(unsafe { Box::from_raw(self.memory.as_ptr()) });
        }
    }
}

/// One instance of a pipe: our end of it, and after [`Self::accept`] a client at the other.
pub struct PipeEnd {
    pipe: OwnedHandle,
    /// For a client, and then for what it says.
    input: Request,
    /// What was read and not taken yet.
    unread: Range<usize>,
    /// Why there is no more to read.
    end: Option<i32>,
    output: Request,
    /// Whether something written to this client was not read in full.
    unread_words: bool,
}

impl PipeEnd {
    fn new(name: &[u16], access: &Descriptor, instances: usize, kept: u32, first: bool) -> io::Result<Self> {
        let first = if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
        let attributes = access.attributes();
        // SAFETY: the name ends in a zero, and it and the attributes live through the call.
        let raw = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | first,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                instances as u32,
                kept,
                BUFFER,
                0,
                &raw const attributes,
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a new handle that nothing else owns.
        let pipe = unsafe { OwnedHandle::from_raw_handle(raw.cast()) };
        let (input, output) = (Request::new()?, Request::new()?);
        let mut end = Self { pipe, input, unread: 0..0, end: None, output, unread_words: false };
        end.listen()?;
        Ok(end)
    }

    pub(super) fn raw(&self) -> HANDLE {
        self.pipe.as_raw_handle().cast()
    }

    /// Signaled when a client has come, and then as long as there is something to read, its end included.
    pub fn input_event(&self) -> RawObject {
        self.input.event.as_raw_handle() as RawObject
    }

    /// Signaled when there may be room again after [`Self::write`] had none.
    pub fn output_event(&self) -> RawObject {
        self.output.event.as_raw_handle() as RawObject
    }

    /// Wait for a client, after [`Self::hang_up`].
    pub fn listen(&mut self) -> io::Result<()> {
        let next = self.input.next();
        // SAFETY: our own pipe, and memory that stays until the request is over.
        let ok = unsafe { ConnectNamedPipe(self.raw(), next) };
        let Err(err) = self.input.started(ok) else { return Ok(()) };
        match err.raw_os_error().map(|code| code as u32) {
            // One was there already, or has even left again, so there is no request to say so.
            Some(ERROR_PIPE_CONNECTED | ERROR_NO_DATA) => signal_event(self.input_event()),
            _ => Err(err),
        }
    }

    /// Whether a client has come, to be read and written to from here on.
    pub fn accept(&mut self) -> io::Result<bool> {
        match self.input.result(&self.pipe, false) {
            Ok(_) => {
                self.start_read();
                Ok(true)
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(false),
            Err(_) => self.disconnect().map(|()| false),
        }
    }

    fn start_read(&mut self) {
        let (next, data) = (self.input.next(), self.input.data());
        // SAFETY: our own pipe, and memory that stays until the request is over.
        let ok = unsafe { ReadFile(self.raw(), data, CHUNK as u32, null_mut(), next) };
        if let Err(err) = self.input.started(ok) {
            self.has_ended(&err);
        }
    }

    fn has_ended(&mut self, err: &io::Error) {
        self.end = err.raw_os_error();
        // Without a request nothing else says that there is something to look at.
        let _ = signal_event(self.input_event());
    }

    /// Like a socket that doesn't block. 0 is the client's end, after all it said.
    pub fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if !self.unread.is_empty() {
                let len = buf.len().min(self.unread.len());
                // SAFETY: that much was read into our own memory, and no request is under way.
                unsafe { self.input.data().add(self.unread.start).copy_to(buf.as_mut_ptr(), len) };
                self.unread.start += len;
                if self.unread.is_empty() {
                    self.start_read();
                }
                return Ok(len);
            }
            if let Some(code) = self.end {
                let err = io::Error::from_raw_os_error(code);
                return if err.kind() == ErrorKind::BrokenPipe { Ok(0) } else { Err(err) };
            }
            match self.input.result(&self.pipe, false) {
                // A client may write nothing at all.
                Ok(0) => self.start_read(),
                Ok(len) => self.unread = 0..len,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Err(e),
                Err(e) => self.has_ended(&e),
            }
        }
    }

    /// Like a socket that doesn't block: how much of it was taken, or `WouldBlock` while the client has yet
    /// to read what was written before.
    pub fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.last_write(false)?;
        let len = data.len().min(CHUNK);
        if len == 0 {
            return Ok(0);
        }
        let (next, copy) = (self.output.next(), self.output.data());
        // SAFETY: our own memory, with room for it, and no request is under way.
        unsafe { copy.copy_from(data.as_ptr(), len) };
        // SAFETY: our own pipe, and memory that stays until the request is over.
        let ok = unsafe { WriteFile(self.raw(), copy, len as u32, null_mut(), next) };
        self.output.started(ok).inspect_err(|_| self.unread_words = true).map(|()| len)
    }

    fn last_write(&mut self, wait: bool) -> io::Result<()> {
        let result = self.output.result(&self.pipe, wait);
        self.unread_words |= result.as_ref().is_err_and(|e| e.kind() != ErrorKind::WouldBlock);
        result.map(drop)
    }

    /// On an unbuffered pipe, whether the client has read all that was written.
    pub fn all_read(&mut self) -> io::Result<bool> {
        match self.last_write(false) {
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(false),
            result => result.map(|()| true),
        }
    }

    /// What Windows says of this end, if it does.
    fn state(&self) -> Option<FILE_PIPE_LOCAL_INFORMATION> {
        let mut status = IO_STATUS_BLOCK::default();
        let mut info = FILE_PIPE_LOCAL_INFORMATION::default();
        // SAFETY: our own pipe, and `info` is what this class of information is written to.
        let rc = unsafe {
            NtQueryInformationFile(
                self.raw(),
                &raw mut status,
                (&raw mut info).cast(),
                size_of::<FILE_PIPE_LOCAL_INFORMATION>() as u32,
                FilePipeLocalInformation,
            )
        };
        (rc >= 0).then_some(info)
    }

    /// Whether the client has hung up, although what it said may still wait to be read.
    pub fn client_left(&self) -> bool {
        self.state().is_some_and(|state| state.NamedPipeState == FILE_PIPE_CLOSING_STATE)
    }

    /// End both requests, and wait until Windows is done with their memory.
    fn cancel(&mut self) {
        // SAFETY: our own pipe. Without a structure all of its requests are meant.
        unsafe { CancelIoEx(self.raw(), null()) };
        let _ = self.input.result(&self.pipe, true);
        let _ = self.last_write(true);
    }

    /// Send the client away, along with what it has not read. On an unbuffered pipe this says whether that was
    /// nothing. It is certain, as the client can read no more from here on.
    pub fn hang_up(&mut self) -> bool {
        // Before the requests are ended. One that is cancelled while the client reads the last of it may count
        // as cancelled, although all of it was read.
        // SAFETY: our own pipe.
        unsafe { DisconnectNamedPipe(self.raw()) };
        self.cancel();
        (self.unread, self.end) = (0..0, None);
        !std::mem::take(&mut self.unread_words)
    }

    /// Send the client away, along with what it has not read, and wait for the next one.
    pub fn disconnect(&mut self) -> io::Result<()> {
        self.hang_up();
        self.listen()
    }
}

/// What the client has not read yet stays for it, as on a socket.
impl Drop for PipeEnd {
    fn drop(&mut self) {
        self.cancel();
    }
}
