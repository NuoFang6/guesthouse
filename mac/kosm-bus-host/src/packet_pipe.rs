// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Windows' counterpart of a `SOCK_SEQPACKET` socket between two programs of one user: a named pipe that
//! keeps its messages apart.

use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use windows::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_NOT_CONNECTED, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0, WIN32_ERROR,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_ANONYMOUS,
    WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE,
    PIPE_WAIT, SetNamedPipeHandleState,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::{HSTRING, w};

/// What waits for the other end each way, a third of a second of sound. More than that is lost.
const ROOM: u32 = 64 * 1024;

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

fn code(error: &windows::core::Error) -> Option<WIN32_ERROR> {
    WIN32_ERROR::from_error(error)
}

/// An owner's access list in the form Windows takes it.
struct Access(PSECURITY_DESCRIPTOR);

impl Access {
    /// All for the user who makes the pipe and nothing for anybody else, nor for what that user runs with
    /// less trust, such as a browser's sandbox.
    fn of_owner() -> io::Result<Self> {
        let mut list = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the text ends in a zero, and there is a place for the descriptor.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                w!("D:P(A;;GA;;;OW)S:(ML;;NWNR;;;ME)"),
                SDDL_REVISION_1,
                &raw mut list,
                None,
            )?;
        }
        Ok(Self(list))
    }
}

impl Drop for Access {
    fn drop(&mut self) {
        // SAFETY: Windows allocated it for us, and nothing uses it any more.
        unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

/// One end. Each packet arrives whole or not at all.
pub struct PacketPipe {
    pipe: OwnedHandle,
    /// Signaled when a packet has been sent, and one when one was received, so that each way has its own.
    sent: Mutex<OwnedHandle>,
    received: Mutex<OwnedHandle>,
}

impl PacketPipe {
    /// Makes the pipe with this full name, `\\.\pipe\...`, for one client. Fails if there is one already.
    pub fn serve(name: &Path) -> io::Result<Self> {
        let access = Access::of_owner()?;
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

    /// Opens the pipe of a program that serves it.
    pub fn connect(name: &Path) -> io::Result<Self> {
        let pipe: OwnedHandle = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(FILE_FLAG_OVERLAPPED.0)
            // Whoever serves it learns nothing of us that it could use.
            .security_qos_flags(SECURITY_ANONYMOUS.0)
            .open(name)?
            .into();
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
                let patience = patience.map_or(INFINITE, |time| time.as_millis() as u32);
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

    /// Sends a packet if there is room for it at once, and says whether there was.
    pub fn send(&self, packet: &[u8]) -> io::Result<bool> {
        let sent = self.request(&self.sent, Some(Duration::ZERO), |pipe, overlapped| {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Instant;

    fn name(of: &str) -> PathBuf {
        format!(r"\\.\pipe\guesthouse-test-{of}-{}", std::process::id()).into()
    }

    fn pair(of: &str) -> (PacketPipe, PacketPipe) {
        let served = PacketPipe::serve(&name(of)).unwrap();
        let client = PacketPipe::connect(&name(of)).unwrap();
        assert!(served.accept(Duration::ZERO).unwrap());
        (served, client)
    }

    #[test]
    fn packets_stay_apart_both_ways_and_the_end_is_an_empty_one() {
        let (served, client) = pair("apart");
        let mut packet = [0; 16];
        assert_eq!(client.receive(&mut packet, Some(Duration::ZERO)).unwrap(), None);
        for (from, to) in [(&client, &served), (&served, &client)] {
            assert!(from.send(&[1, 2, 3]).unwrap() && from.send(&[4]).unwrap());
            assert_eq!(to.receive(&mut packet, None).unwrap(), Some(3));
            assert_eq!(packet[..3], [1, 2, 3]);
            assert_eq!(to.receive(&mut packet, None).unwrap(), Some(1));
            assert_eq!(packet[0], 4);
        }
        // What was said before the end is still heard.
        client.send(&[5]).unwrap();
        drop(client);
        assert_eq!(served.receive(&mut packet, None).unwrap(), Some(1));
        assert_eq!(served.receive(&mut packet, None).unwrap(), Some(0));
        assert!(served.send(&[1]).is_err());
    }

    #[test]
    fn an_end_that_takes_nothing_holds_nobody_up_and_gets_whole_packets_later() {
        let (served, client) = pair("full");
        let started = Instant::now();
        let sent = (0..200).filter(|_| client.send(&[7; 4096]).unwrap()).count();
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        assert!((10..=20).contains(&sent), "{sent}");
        let mut packet = [0; 8192];
        for _ in 0..sent {
            assert_eq!(served.receive(&mut packet, Some(Duration::ZERO)).unwrap(), Some(4096));
        }
        assert_eq!(served.receive(&mut packet, Some(Duration::ZERO)).unwrap(), None);
        assert!(client.send(&[8]).unwrap(), "there is room again");
    }

    #[test]
    fn one_waits_for_a_client_as_long_as_it_is_told_and_nobody_else_gets_the_name() {
        let served = PacketPipe::serve(&name("wait")).unwrap();
        assert!(!served.accept(Duration::from_millis(20)).unwrap());
        assert!(PacketPipe::serve(&name("wait")).is_err());
        let _client = PacketPipe::connect(&name("wait")).unwrap();
        assert!(PacketPipe::connect(&name("wait")).is_err(), "there is room for one");
        assert!(served.accept(Duration::ZERO).unwrap());
        assert!(PacketPipe::connect(&name("nobody")).is_err());
    }
}
