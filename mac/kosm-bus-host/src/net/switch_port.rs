// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A card on a port of Hyper-V's virtual switch, by the handle that Windows' `vmsif.dll` gives for it. Who may
//! make one hands it to this process, which can only read and write there.
//!
//! A write is one frame. A read fills its buffer with as many as there are, each after a header of two
//! little-endian words: how long it is, and how far the next header is from this one, or 0 after the last.
//! Microsoft has that nowhere in its documents. It's as OpenVMM has it, their own VMM in the open.

use super::bridged::{BridgedBackend, MIN_RX_BUF_LEN};
use crate::fd::{AsRawFd, OwnedFd, RawFd};
use crate::shm::{drain_doorbell_fd, new_event};
use std::cell::UnsafeCell;
use std::io;
use std::mem::zeroed;
use std::ops::Range;
use std::ptr::{null, null_mut};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::{ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, GetLastError, HANDLE};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// As much as a read ever brings.
const READ_SIZE: usize = 32_765;
/// So that the switch always has one to fill while the other is looked at.
const READS: usize = 2;
/// How many frames may be on their way out. What comes on top is lost, as on any busy network.
const WRITES: usize = 128;
const BATCH_HEADER: usize = 8;
/// Ethernet's shortest frame, without its checksum.
const SHORTEST: usize = 60;
/// Addresses and kind.
const ETHERNET: usize = 14;
/// How long Windows may take to give a buffer back.
const LAST_PATIENCE: Duration = Duration::from_secs(2);

/// Finds the frame whose header is at `at` in a batch, and where the next header is. Nothing if the batch is
/// not one that a switch writes, of which the rest is lost then.
fn frame_at(batch: &[u8], at: usize) -> Option<(Range<usize>, Option<usize>)> {
    let start = at.checked_add(BATCH_HEADER)?;
    let header = batch.get(at..start)?;
    let word = |at: usize| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
    let (len, next) = (word(0) as usize, word(4) as usize);
    let frame = start..start.checked_add(len)?;
    if frame.end > batch.len() {
        return None;
    }
    let next = match next {
        0 => None,
        next if next >= BATCH_HEADER + len => Some(at.checked_add(next)?),
        _ => return None,
    };
    Some((frame, next))
}

/// A buffer that Windows reads into or writes from. It stays where it is until Windows is done with it.
struct Transfer {
    overlapped: UnsafeCell<OVERLAPPED>,
    buffer: UnsafeCell<Box<[u8]>>,
    /// Windows has it.
    busy: bool,
}

enum Outcome {
    /// So many bytes.
    Done(usize),
    Pending,
    Failed(io::Error),
}

impl Transfer {
    fn new(size: usize) -> Box<Self> {
        // SAFETY: all of an OVERLAPPED may be zero, which is how a new one is.
        let overlapped = UnsafeCell::new(unsafe { zeroed() });
        Box::new(Self { overlapped, buffer: UnsafeCell::new(vec![0; size].into()), busy: false })
    }

    /// Hands it to Windows, which sets `event` once it's done.
    fn start(&mut self, port: HANDLE, event: HANDLE, len: usize, write: bool) -> io::Result<()> {
        debug_assert!(!self.busy);
        let overlapped = self.overlapped.get();
        let buffer = self.buffer.get_mut();
        let len = len.min(buffer.len()) as u32;
        // SAFETY: Windows has neither the structure nor the buffer now. Both stay where they are and aren't
        // touched until it's done with them, which `outcome` asks, and `SwitchPort` sees to that at its end.
        let started = unsafe {
            *overlapped = zeroed();
            (*overlapped).hEvent = event;
            if write {
                WriteFile(port, buffer.as_ptr(), len, null_mut(), overlapped)
            } else {
                ReadFile(port, buffer.as_mut_ptr(), len, null_mut(), overlapped)
            }
        };
        // SAFETY: it only reads this thread's last error.
        let error = unsafe { GetLastError() };
        if started == 0 && error != ERROR_IO_PENDING {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        self.busy = true;
        Ok(())
    }

    /// How it went, if it's done. It's ours again then.
    fn outcome(&mut self, port: HANDLE) -> Outcome {
        let mut done = 0;
        // SAFETY: the structure is the one that the transfer was started with, and `done` is writable.
        let ended = unsafe { GetOverlappedResult(port, self.overlapped.get(), &mut done, 0) };
        if ended == 0 {
            // SAFETY: it only reads this thread's last error.
            let error = unsafe { GetLastError() };
            if error == ERROR_IO_INCOMPLETE {
                return Outcome::Pending;
            }
            self.busy = false;
            return Outcome::Failed(io::Error::from_raw_os_error(error as i32));
        }
        self.busy = false;
        Outcome::Done((done as usize).min(self.buffer.get_mut().len()))
    }
}

/// What is left of a read that is done.
#[derive(Clone, Copy)]
struct Batch {
    len: usize,
    next: usize,
}

pub(super) struct SwitchPort {
    port: OwnedFd,
    /// Set when a read is done.
    wake: OwnedFd,
    // Boxed, as Windows has their addresses.
    #[allow(clippy::vec_box)]
    reads: Vec<Box<Transfer>>,
    /// The read that was started first, whose frames are the oldest.
    oldest: usize,
    /// What the oldest read brought, if it's done.
    batch: Option<Batch>,
    #[allow(clippy::vec_box)]
    writes: Vec<Box<Transfer>>,
    /// The write that was started first.
    first_write: usize,
    mtu: u32,
    gone: bool,
}

// SAFETY: the buffers and structures that Windows has are the port's alone, wherever it moves, and Windows
// doesn't mind which thread asks for them.
unsafe impl Send for SwitchPort {}

impl SwitchPort {
    /// `port` has to be open for overlapped use, for reading and writing.
    pub(super) fn new(port: OwnedFd, mtu: u32) -> io::Result<Self> {
        let frame = (mtu as usize + ETHERNET).max(SHORTEST);
        let mut port = Self {
            port,
            wake: OwnedFd::Handle(new_event()?),
            reads: (0..READS).map(|_| Transfer::new(READ_SIZE)).collect(),
            oldest: 0,
            batch: None,
            writes: (0..WRITES).map(|_| Transfer::new(frame)).collect(),
            first_write: 0,
            mtu,
            gone: false,
        };
        for read in 0..READS {
            port.start_read(read)?;
        }
        Ok(port)
    }

    fn handle(&self) -> HANDLE {
        self.port.as_raw_fd().handle()
    }

    fn start_read(&mut self, read: usize) -> io::Result<()> {
        let (port, wake) = (self.handle(), self.wake.as_raw_fd().handle());
        self.reads[read].start(port, wake, READ_SIZE, false)
    }

    fn is_gone(&mut self, why: &io::Error) {
        if !self.gone {
            eprintln!("guesthouse-net-helper: the switch's port has gone: {why}");
        }
        self.gone = true;
    }

    /// The batch to take frames from, or nothing if there is none yet. Every start of a read takes the event
    /// back, so the oldest is only ever looked at after the last start.
    fn batch(&mut self) -> Option<Batch> {
        if self.batch.is_none() && !self.gone {
            let port = self.handle();
            match self.reads[self.oldest].outcome(port) {
                Outcome::Done(len) => self.batch = Some(Batch { len, next: 0 }),
                Outcome::Pending => {}
                Outcome::Failed(why) => self.is_gone(&why),
            }
        }
        self.batch
    }

    fn batch_is_read(&mut self) {
        self.batch = None;
        if let Err(why) = self.start_read(self.oldest) {
            self.is_gone(&why);
        }
        self.oldest = (self.oldest + 1) % READS;
    }
}

impl BridgedBackend for SwitchPort {
    fn wake_fd(&self) -> RawFd {
        self.wake.as_raw_fd()
    }

    fn drain_wake(&self) {
        drain_doorbell_fd(self.wake.as_raw_fd());
    }

    fn read_packet(&mut self, buf: &mut [u8]) -> io::Result<Option<usize>> {
        let Some(Batch { len, next }) = self.batch() else { return Ok(None) };
        let batch = &self.reads[self.oldest].buffer.get_mut()[..len];
        let Some((frame, next)) = frame_at(batch, next) else {
            self.batch_is_read();
            // As one that is too short to be a frame, so that the caller comes back for the next.
            return Ok(Some(0));
        };
        // One that is too long for the buffer is too long for the guest as well.
        let read = if frame.len() <= buf.len() { frame.len() } else { 0 };
        buf[..read].copy_from_slice(&batch[frame.start..frame.start + read]);
        match next {
            Some(next) => self.batch = Some(Batch { len, next }),
            None => self.batch_is_read(),
        }
        Ok(Some(read))
    }

    fn write_packet(&mut self, frame: &[u8]) -> io::Result<()> {
        let port = self.handle();
        let write = &mut self.writes[self.first_write];
        if write.busy && matches!(write.outcome(port), Outcome::Pending) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let buffer = write.buffer.get_mut();
        if frame.len() > buffer.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let len = frame.len().max(SHORTEST);
        buffer[..frame.len()].copy_from_slice(frame);
        // Not what an earlier frame left there.
        buffer[frame.len()..len].fill(0);
        write.start(port, null_mut(), len, true)?;
        self.first_write = (self.first_write + 1) % WRITES;
        Ok(())
    }

    fn max_packet_size(&self) -> usize {
        (self.mtu as usize + ETHERNET).max(MIN_RX_BUF_LEN)
    }

    fn mtu(&self) -> u32 {
        self.mtu
    }

    fn gone(&self) -> bool {
        self.gone
    }
}

impl Drop for SwitchPort {
    fn drop(&mut self) {
        let port = self.handle();
        // SAFETY: no memory is passed, and the handle is open.
        unsafe { CancelIoEx(port, null()) };
        let deadline = std::time::Instant::now() + LAST_PATIENCE;
        for mut transfer in self.reads.drain(..).chain(self.writes.drain(..)) {
            while transfer.busy && matches!(transfer.outcome(port), Outcome::Pending) {
                if std::time::Instant::now() > deadline {
                    // Windows may still write to it.
                    std::mem::forget(transfer);
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

#[cfg(test)]
pub(super) mod stand_in;
#[cfg(test)]
mod tests;
