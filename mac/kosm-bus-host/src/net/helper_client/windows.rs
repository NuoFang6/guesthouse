// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The VMM's side of the net helper process on Windows: starting it, and noticing that it has gone.

use super::helper::{ANSWER, NetHelperProgram, NetHelperSetup, SharedHandles, read_answer, write_setup};
use crate::fd::{AsRawFd, OwnedFd, RawFd};
use crate::shm::{kick_doorbell_fd, new_event};
use guesthouse_jail::windows::{Handles, start_unjailed};
use std::ffi::{OsStr, OsString};
use std::io::{self, PipeReader, PipeWriter, Read};
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Memory::{SECTION_MAP_READ, SECTION_MAP_WRITE};
use windows_sys::Win32::System::Threading::{
    EVENT_MODIFY_STATE, GetCurrentProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    SYNCHRONIZATION_SYNCHRONIZE, TerminateProcess, WaitForSingleObject,
};

/// A busy PC takes its time to start a program.
const START_PATIENCE: Duration = Duration::from_secs(30);
/// How long Windows may take to clear away a helper that was ended.
const END_PATIENCE_MS: u32 = 2000;
/// More than a helper has to say before its answer, also the one a test starts.
const MOST_OUTPUT: usize = 1024 * 1024;

/// What the helper gets of the VMM's, each with no more rights than it needs.
pub(super) struct Shared {
    pub(super) section: RawFd,
    pub(super) wake: RawFd,
    pub(super) tx_doorbell: RawFd,
    pub(super) rx_doorbell: RawFd,
}

/// A running net helper, which ends when this is dropped.
pub(super) struct NetHelperClient {
    /// Only good for waiting for its end and for ending it.
    process: OwnedFd,
    /// The helper runs for as long as this is open.
    _lifeline: PipeWriter,
    reset: OwnedFd,
    ports: Vec<(u16, bool)>,
}

/// Copies a handle of this process into `process`, which may be this one, with the rights given.
fn duplicate(handle: HANDLE, process: HANDLE, rights: u32) -> io::Result<HANDLE> {
    let mut copy = null_mut();
    // SAFETY: `copy` is writable, and Windows checks the handles.
    let done = unsafe { DuplicateHandle(GetCurrentProcess(), handle, process, &raw mut copy, rights, 0, 0) };
    if done == 0 { Err(io::Error::last_os_error()) } else { Ok(copy) }
}

/// Ends a helper, which has nothing to save, and which may not be able to end by itself.
fn end(process: HANDLE) {
    // SAFETY: a helper this process started, by a handle it has for it. No memory is passed.
    unsafe {
        TerminateProcess(process, 1);
        WaitForSingleObject(process, END_PATIENCE_MS);
    }
}

/// Finds the helper's answer in what it writes.
fn wait_for_answer(output: &mut impl Read) -> io::Result<Vec<(u16, bool)>> {
    let mut text = Vec::new();
    let mut chunk = [0u8; 1024];
    while text.len() < MOST_OUTPUT {
        let got = output.read(&mut chunk)?;
        if got == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the net helper ended without a word"));
        }
        text.extend_from_slice(&chunk[..got]);
        // What comes after the last line end is not all there yet.
        let Some(end) = text.iter().rposition(|byte| *byte == b'\n') else { continue };
        for line in text[..end].split(|byte| *byte == b'\n') {
            if let Some(answer) = str::from_utf8(line).ok().and_then(|line| line.strip_prefix(ANSWER)) {
                return read_answer(answer);
            }
        }
    }
    Err(io::Error::new(io::ErrorKind::InvalidData, "the net helper says too much"))
}

impl NetHelperClient {
    /// Starts the helper and waits until its network runs.
    pub(super) fn spawn(
        program: &NetHelperProgram,
        setup: &NetHelperSetup,
        shared: &Shared,
    ) -> io::Result<Self> {
        let (its_input, input) = io::pipe()?;
        let (output, its_output) = io::pipe()?;
        let handles = Handles {
            stdin: Some(its_input.into()),
            stdout: Some(its_output.into()),
            // A program without a console has none.
            stderr: io::stderr().as_handle().try_clone_to_owned().ok(),
        };
        let arguments: Vec<&OsStr> = program.arguments.iter().map(OsString::as_os_str).collect();
        let owned = start_unjailed(&program.path, &arguments, handles)
            .map_err(|err| io::Error::new(err.kind(), format!("starting the net helper: {err}")))?;
        let process: HANDLE = owned.as_raw_handle().cast();
        let started = Self::introduce(process, input, output, setup, shared);
        if started.is_err() {
            end(process);
        }
        started
    }

    fn introduce(
        process: HANDLE,
        mut input: PipeWriter,
        mut output: PipeReader,
        setup: &NetHelperSetup,
        shared: &Shared,
    ) -> io::Result<Self> {
        let reset = OwnedFd::Handle(new_event()?);
        let give = |fd: RawFd, rights| Ok::<_, io::Error>(duplicate(fd.handle(), process, rights)? as usize);
        const LISTEN: u32 = SYNCHRONIZATION_SYNCHRONIZE | EVENT_MODIFY_STATE;
        let handles = SharedHandles {
            section: give(shared.section, SECTION_MAP_READ | SECTION_MAP_WRITE)?,
            wake: give(shared.wake, EVENT_MODIFY_STATE)?,
            tx_doorbell: give(shared.tx_doorbell, LISTEN)?,
            rx_doorbell: give(shared.rx_doorbell, LISTEN)?,
            reset: give(reset.as_raw_fd(), LISTEN)?,
        };

        // On a thread of its own, as neither pipe has a time limit. If time runs out, the helper is ended,
        // which ends the thread too.
        let (told, answer) = mpsc::channel();
        let setup = setup.clone();
        thread::Builder::new().name("net-helper-start".to_owned()).spawn(move || {
            let result = write_setup(&mut input, &setup, handles);
            // A helper that ended before it read everything may still have said why.
            let result = match (wait_for_answer(&mut output), result) {
                (Ok(ports), Ok(())) => Ok((ports, input)),
                (Err(err), _) | (_, Err(err)) => Err(err),
            };
            let _ = told.send(result);
        })?;
        let (ports, input) = answer.recv_timeout(START_PATIENCE).unwrap_or_else(|_| {
            Err(io::Error::new(io::ErrorKind::TimedOut, "the net helper doesn't answer"))
        })?;

        // The handle the start gave could do anything to the helper, which has rights this process may
        // give up.
        // SAFETY: `GetCurrentProcess` gives a constant.
        let this = unsafe { GetCurrentProcess() };
        let limited = duplicate(process, this, PROCESS_SYNCHRONIZE | PROCESS_TERMINATE)?;
        // SAFETY: a new handle that nothing else owns.
        let limited = unsafe { OwnedHandle::from_raw_handle(limited.cast()) };
        Ok(Self { process: OwnedFd::Handle(limited), _lifeline: input, reset, ports })
    }

    /// The ports the forwards listen on, in the setup's order, and whether each is a UDP one.
    pub(super) fn bound_ports(&self) -> &[(u16, bool)] {
        &self.ports
    }

    /// Becomes ready when the helper ends.
    pub(super) fn process(&self) -> RawFd {
        self.process.as_raw_fd()
    }

    /// Whether the helper has ended, or does so within this time.
    pub(super) fn ended(&self, patience_ms: u32) -> bool {
        // SAFETY: no memory is passed, and the handle is our own.
        unsafe { WaitForSingleObject(self.process.as_raw_fd().handle(), patience_ms) == WAIT_OBJECT_0 }
    }

    /// Asks for a reset, which shows in the rings when it is done.
    pub(super) fn send_reset(&mut self) -> io::Result<()> {
        self.ping()?;
        kick_doorbell_fd(self.reset.as_raw_fd());
        Ok(())
    }

    /// Whether the helper is still there.
    pub(super) fn ping(&mut self) -> io::Result<()> {
        if self.ended(0) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "the net helper has gone"));
        }
        Ok(())
    }
}

impl Drop for NetHelperClient {
    fn drop(&mut self) {
        end(self.process.as_raw_fd().handle());
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Another handle of a helper, only good for waiting.
    pub(in crate::net) fn copy_of(process: RawFd) -> OwnedFd {
        // SAFETY: `GetCurrentProcess` gives a constant.
        let this = unsafe { GetCurrentProcess() };
        let copy = duplicate(process.handle(), this, PROCESS_SYNCHRONIZE).unwrap();
        // SAFETY: a new handle that nothing else owns.
        OwnedFd::Handle(unsafe { OwnedHandle::from_raw_handle(copy.cast()) })
    }

    /// Ends a helper that this test started, as a crash would.
    pub(in crate::net) fn end(process: RawFd) {
        // SAFETY: the handle is one that the test's own helper was given to it by.
        assert_ne!(unsafe { TerminateProcess(process.handle(), 9) }, 0);
    }
}
