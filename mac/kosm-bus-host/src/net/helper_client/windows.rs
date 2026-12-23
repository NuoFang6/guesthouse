// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The VMM's side of the net helper process on Windows: starting it, and noticing that it has gone.

use super::helper::{ANSWER, NetHelperSetup, SharedHandles, read_answer, write_setup};
use crate::fd::{AsRawFd, OwnedFd, RawFd};
use crate::shm::{kick_doorbell_fd, new_event};
use std::io::{self, Read};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::ptr::null_mut;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Memory::{SECTION_MAP_READ, SECTION_MAP_WRITE};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, EVENT_MODIFY_STATE, GetCurrentProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    SYNCHRONIZATION_SYNCHRONIZE, TerminateProcess, WaitForSingleObject,
};

/// A busy PC takes its time to start a program.
const START_PATIENCE: Duration = Duration::from_secs(30);
/// How long the helper may take to end by itself.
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
    lifeline: Option<ChildStdin>,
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

/// Finds the helper's answer in what it writes.
fn wait_for_answer(output: &mut ChildStdout) -> io::Result<Vec<(u16, bool)>> {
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
    /// Starts `command`, which has to end up in [`super::helper::run_net_helper`], and waits until its
    /// network runs.
    pub(super) fn spawn(command: &mut Command, setup: &NetHelperSetup, shared: &Shared) -> io::Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|err| io::Error::new(err.kind(), format!("starting the net helper: {err}")))?;
        let started = Self::introduce(&mut child, setup, shared);
        if started.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        started
    }

    fn introduce(child: &mut Child, setup: &NetHelperSetup, shared: &Shared) -> io::Result<Self> {
        let (Some(mut input), Some(mut output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(io::Error::other("the net helper has no input or output"));
        };
        let process: HANDLE = child.as_raw_handle().cast();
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
        Ok(Self { process: OwnedFd::Handle(limited), lifeline: Some(input), reset, ports })
    }

    /// The ports the forwards listen on, in the setup's order, and whether each is a UDP one.
    pub(super) fn bound_ports(&self) -> &[(u16, bool)] {
        &self.ports
    }

    /// Becomes ready when the helper ends.
    pub(super) fn process(&self) -> RawFd {
        self.process.as_raw_fd()
    }

    fn ended(&self, patience_ms: u32) -> bool {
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
        self.lifeline = None;
        if !self.ended(END_PATIENCE_MS) {
            // SAFETY: the helper this process started, by the handle it got for it.
            unsafe { TerminateProcess(self.process.as_raw_fd().handle(), 1) };
        }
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
