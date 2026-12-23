// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Reads and writes of the file itself. Whatever goes into it goes through here, so that a test can stand in
//! for the disk and lose what it wants of it.

use std::fs::File;
use std::io;
#[cfg(test)]
use std::sync::Arc;

use super::bits::PAGE;
use super::log::Replay;
#[cfg(test)]
use super::tests::fake::Fake;
use crate::mem::volatile_copy_to_guest;
use crate::os::{AsRawObject, FileExt, read_vectored_at, write_vectored_at};
use crate::storage::{BlockFlushMode, transfer};

pub(super) enum Medium {
    File(File),
    #[cfg(test)]
    Fake(Arc<Fake>),
}

impl Medium {
    pub(super) fn len(&self) -> io::Result<u64> {
        match self {
            Self::File(file) => Ok(file.metadata()?.len()),
            #[cfg(test)]
            Self::Fake(fake) => Ok(fake.len()),
        }
    }

    /// What is new reads as zeros.
    pub(super) fn set_len(&self, len: u64) -> io::Result<()> {
        match self {
            Self::File(file) => file.set_len(len),
            #[cfg(test)]
            Self::Fake(fake) => fake.set_len(len),
        }
    }

    pub(super) fn read(&self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        match self {
            Self::File(file) => file.read_exact_at(buf, at),
            #[cfg(test)]
            Self::Fake(fake) => fake.read(at, buf),
        }
    }

    pub(super) fn write(&self, at: u64, data: &[u8]) -> io::Result<()> {
        match self {
            Self::File(file) => file.write_all_at(data, at),
            #[cfg(test)]
            Self::Fake(fake) => fake.write(at, data),
        }
    }

    pub(super) fn write_zeros(&self, mut at: u64, mut len: u64) -> io::Result<()> {
        static ZEROS: [u8; 1 << 16] = [0; 1 << 16];
        while len != 0 {
            let n = len.min(ZEROS.len() as u64);
            self.write(at, &ZEROS[..n as usize])?;
            at += n;
            len -= n;
        }
        Ok(())
    }

    /// Everything written so far is on the disk after this.
    pub(super) fn sync(&self, mode: BlockFlushMode) -> io::Result<()> {
        match self {
            Self::File(file) if mode == BlockFlushMode::Barrier => crate::os::sync_file_barrier(file),
            Self::File(file) => crate::os::sync_file_full(file),
            #[cfg(test)]
            Self::Fake(fake) => fake.sync(),
        }
    }

    /// # Safety
    /// Each span must be writable memory.
    unsafe fn read_guest(&self, at: u64, spans: &[(*mut u8, usize)]) -> io::Result<()> {
        match self {
            Self::File(file) => transfer(
                at,
                spans,
                |ptr| ptr,
                false,
                |at, pieces| {
                    // SAFETY: `transfer` only joins and divides the caller's spans.
                    unsafe { read_vectored_at(file.as_raw_object(), at, pieces) }
                },
            ),
            #[cfg(test)]
            Self::Fake(fake) => spans
                .iter()
                .try_fold(at, |at, &(ptr, len)| {
                    // SAFETY: writable as the caller promised, and a test's memory has no guest that writes to it.
                    fake.read(at, unsafe { std::slice::from_raw_parts_mut(ptr, len) })
                        .map(|()| at + len as u64)
                })
                .map(drop),
        }
    }

    /// # Safety
    /// Each span must be readable memory.
    pub(super) unsafe fn write_guest(&self, at: u64, spans: &[(*const u8, usize)]) -> io::Result<()> {
        match self {
            Self::File(file) => transfer(
                at,
                spans,
                |ptr: *const u8| ptr.cast_mut(),
                true,
                |at, pieces| {
                    // SAFETY: `transfer` only joins and divides the caller's spans.
                    unsafe { write_vectored_at(file.as_raw_object(), at, pieces) }
                },
            ),
            #[cfg(test)]
            Self::Fake(fake) => {
                // SAFETY: readable as the caller promised, and a test's memory has no guest that writes to it.
                let parts = spans.iter().map(|&(ptr, len)| unsafe { std::slice::from_raw_parts(ptr, len) });
                fake.write(at, &parts.collect::<Vec<_>>().concat())
            }
        }
    }
}

/// # Safety
/// Each span must be writable memory.
unsafe fn through_buffer(
    spans: &[(*mut u8, usize)],
    read: impl FnOnce(&mut [u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut data = vec![0; spans.iter().map(|(_, len)| len).sum()];
    read(&mut data)?;
    let mut rest = &data[..];
    for &(ptr, len) in spans {
        let part;
        (part, rest) = rest.split_at(len);
        // SAFETY: writable as the caller promised, and the buffer is our own.
        unsafe { volatile_copy_to_guest(part, ptr) };
    }
    Ok(())
}

/// The file as it is with its log replayed. One that is only read is never changed for that, so what its log
/// holds is laid over what is read from it.
pub(super) struct View {
    pub(super) medium: Medium,
    /// How long the file is.
    real: u64,
    over: Option<Replay>,
}

impl View {
    pub(super) fn new(medium: Medium, real: u64, over: Option<Replay>) -> Self {
        Self { medium, real, over }
    }

    /// How long the file is, or would be if all of its log were replayed.
    pub(super) fn len(&self) -> u64 {
        self.over.as_ref().map_or(self.real, |over| over.len)
    }

    /// How long it is now.
    pub(super) fn real_len(&self) -> u64 {
        self.real
    }

    /// Nothing is in the file behind `len`. So whatever the log does there is left out, and the file doesn't
    /// become longer than this.
    pub(super) fn end_at(&mut self, len: u64) {
        let Some(over) = &mut self.over else { return };
        over.len = len;
        over.pages.retain(|at, _| at + PAGE as u64 <= len);
        over.zeros.retain(|zeros| zeros.start < len);
        if let Some(last) = over.zeros.last_mut() {
            last.end = last.end.min(len);
        }
    }

    /// Replays the log for good. A crash in the middle of it is no harm, as the log is still there.
    pub(super) fn replay(&mut self) -> io::Result<()> {
        let Some(over) = &self.over else { return Ok(()) };
        if over.len > self.real {
            self.medium.set_len(over.len)?;
        }
        // Behind the old end all is zeros already.
        for zeros in &over.zeros {
            self.medium.write_zeros(zeros.start, zeros.end.min(self.real).saturating_sub(zeros.start))?;
        }
        for (at, page) in &over.pages {
            self.medium.write(*at, &page[..])?;
        }
        self.real = over.len;
        self.over = None;
        Ok(())
    }

    pub(super) fn read(&self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let Some(over) = &self.over else { return self.medium.read(at, buf) };
        let there = self.real.saturating_sub(at).min(buf.len() as u64) as usize;
        let (old, new) = buf.split_at_mut(there);
        self.medium.read(at, old)?;
        new.fill(0);
        let end = at + buf.len() as u64;
        let first = over.zeros.partition_point(|zeros| zeros.end <= at);
        for zeros in over.zeros[first..].iter().take_while(|zeros| zeros.start < end) {
            buf[(zeros.start.max(at) - at) as usize..(zeros.end.min(end) - at) as usize].fill(0);
        }
        let first = at - at % PAGE as u64;
        for (start, page) in over.pages.range(first..end) {
            let (from, to) = (at.max(*start), end.min(start + PAGE as u64));
            buf[(from - at) as usize..(to - at) as usize]
                .copy_from_slice(&page[(from - start) as usize..(to - start) as usize]);
        }
        Ok(())
    }

    /// # Safety
    /// Each span must be writable memory.
    pub(super) unsafe fn read_guest(&self, at: u64, spans: &[(*mut u8, usize)]) -> io::Result<()> {
        // SAFETY: as the caller promised.
        unsafe {
            match self.over {
                None => self.medium.read_guest(at, spans),
                Some(_) => through_buffer(spans, |buf| self.read(at, buf)),
            }
        }
    }
}

/// The memory of a request, handed out from its start on.
pub(super) struct Memory<'a, P> {
    spans: &'a [(P, usize)],
    /// How much of the first span is handed out.
    skip: usize,
}

/// A pointer to the guest's memory or our own, to read or to write.
pub(super) trait Pointer: Copy {
    fn forward(self, by: usize) -> Self;
}

impl Pointer for *mut u8 {
    fn forward(self, by: usize) -> Self {
        self.wrapping_add(by)
    }
}

impl Pointer for *const u8 {
    fn forward(self, by: usize) -> Self {
        self.wrapping_add(by)
    }
}

impl<'a, P: Pointer> Memory<'a, P> {
    pub(super) fn new(spans: &'a [(P, usize)]) -> Self {
        Self { spans, skip: 0 }
    }

    /// The next `len` bytes, or what is left.
    pub(super) fn take(&mut self, len: u64) -> Vec<(P, usize)> {
        let mut left = len as usize;
        let mut taken = Vec::new();
        while left != 0
            && let Some(&(ptr, size)) = self.spans.first()
        {
            let n = left.min(size - self.skip);
            if n != 0 {
                taken.push((ptr.forward(self.skip), n));
            }
            left -= n;
            self.skip += n;
            if self.skip == size {
                self.spans = &self.spans[1..];
                self.skip = 0;
            }
        }
        taken
    }
}
