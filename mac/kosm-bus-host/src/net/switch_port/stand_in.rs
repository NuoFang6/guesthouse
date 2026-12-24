// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What stands in for a port of Hyper-V's virtual switch, which only an administrator can make, and which can
//! cut the PC's own connection for a moment. It's a named pipe with whole messages, read and written as the
//! switch's cards are. The tests of the VMM and of the service's part have it too.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::Pipes::{
    CreateNamedPipeW, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PeekNamedPipe,
    SetNamedPipeHandleState,
};

/// Room for a few hundred frames each way.
const ROOM: u32 = 1 << 20;

/// The network behind the port.
#[derive(Debug)]
pub struct StandIn {
    network: File,
}

/// A port for the helper, and what is behind it.
pub fn stand_in() -> (OwnedHandle, StandIn) {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let name = format!(r"\\.\pipe\guesthouse-switch-test-{}-{count}", std::process::id());
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: the name ends in a zero, and there are no attributes.
    let port = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            ROOM,
            ROOM,
            0,
            null(),
        )
    };
    assert_ne!(port, INVALID_HANDLE_VALUE, "{}", std::io::Error::last_os_error());
    // SAFETY: a new handle that nothing else owns.
    let port = unsafe { OwnedHandle::from_raw_handle(port.cast()) };
    let network = OpenOptions::new().read(true).write(true).open(&name).unwrap();
    let mode = PIPE_READMODE_MESSAGE;
    // SAFETY: the pipe is open, `mode` is readable, and the other two may be missing.
    let set = unsafe { SetNamedPipeHandleState(network.as_raw_handle().cast(), &mode, null(), null()) };
    assert_ne!(set, 0, "{}", std::io::Error::last_os_error());
    (port, StandIn { network })
}

/// `frames` as a switch hands them over, all in one read.
pub fn batch(frames: &[&[u8]]) -> Vec<u8> {
    let mut batch = Vec::new();
    for (n, frame) in frames.iter().enumerate() {
        // The next header is where a number of eight bytes may be.
        let whole = (8 + frame.len()).next_multiple_of(8);
        let next = if n + 1 == frames.len() { 0 } else { whole };
        batch.extend((frame.len() as u32).to_le_bytes());
        batch.extend((next as u32).to_le_bytes());
        batch.extend(*frame);
        batch.resize(batch.len() + whole - 8 - frame.len(), 0xee);
    }
    batch
}

impl StandIn {
    pub fn send(&self, frames: &[&[u8]]) {
        self.send_as_it_is(&batch(frames));
    }

    pub fn send_as_it_is(&self, batch: &[u8]) {
        assert_eq!((&self.network).write(batch).unwrap(), batch.len());
    }

    /// How long the next frame is that came out of the port, or nothing if nobody has the port any more.
    pub fn waiting(&self) -> Option<u32> {
        let mut there = 0;
        // SAFETY: the pipe is open, `there` is writable, and the others may be missing.
        let peeked = unsafe {
            let pipe = self.network.as_raw_handle().cast();
            PeekNamedPipe(pipe, null_mut(), 0, null_mut(), &mut there, null_mut())
        };
        (peeked != 0).then_some(there)
    }

    /// The next frame that came out of the port, or nothing in this time.
    pub fn next_within(&self, patience: Duration) -> Option<Vec<u8>> {
        let end = Instant::now() + patience;
        loop {
            if self.waiting().expect("the port has gone") > 0 {
                let mut frame = vec![0; 1 << 16];
                let len = (&self.network).read(&mut frame).unwrap();
                frame.truncate(len);
                return Some(frame);
            }
            if Instant::now() > end {
                return None;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// The next frame that `wanted` takes.
    pub fn next(&self, wanted: impl Fn(&[u8]) -> bool) -> Vec<u8> {
        loop {
            let frame = self.next_within(Duration::from_secs(20)).expect("the frame never came");
            if wanted(&frame) {
                return frame;
            }
        }
    }
}
