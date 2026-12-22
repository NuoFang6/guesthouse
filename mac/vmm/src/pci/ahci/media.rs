// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Read-only CD/DVD-ROM ISO media wrapper (`CdromMedia`) and bounded PRDT DMA writer.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;

use super::regs::{CDROM_SECTOR_SIZE, MAX_ATAPI_TRANSFER_BYTES, MAX_PRDT_ENTRIES};
use crate::mem::GuestMemory;

/// Read-only ISO disc image attached to an AHCI ATAPI CD-ROM port.
#[derive(Debug)]
pub struct CdromMedia {
    file: File,
    byte_len: u64,
    sector_count: u64,
}

impl CdromMedia {
    /// Open `path` read-only with `O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK` and verify via `fstat`
    /// that it refers to a regular file (rejecting symlinks, directories, FIFOs, and device nodes).
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path)?;
        Self::from_fd(OwnedFd::from(file))
    }

    /// Construct [`CdromMedia`] from an already-opened file descriptor (such as one received via
    /// `SCM_RIGHTS` under strict Seatbelt confinement).
    ///
    /// Sets `FD_CLOEXEC`, verifies the descriptor is readable and refers to a regular file
    /// (`S_ISREG`) via `fstat`, and derives the byte length and 2048-byte sector count.
    pub fn from_fd(fd: OwnedFd) -> io::Result<Self> {
        let raw = fd.as_raw_fd();
        // SAFETY: `fd` is a valid owned file descriptor.
        unsafe {
            let _ = libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        // SAFETY: `raw` is a valid open file descriptor.
        let fl = unsafe { libc::fcntl(raw, libc::F_GETFL) };
        if fl < 0 {
            return Err(io::Error::last_os_error());
        }
        if (fl & libc::O_ACCMODE) == libc::O_WRONLY {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "CD-ROM media fd must be opened for reading",
            ));
        }

        // SAFETY: `libc::stat` is a plain C struct; zero-initializing before `fstat` is valid.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `raw` is a valid open descriptor and `st` is a valid writable `stat` buffer.
        if unsafe { libc::fstat(raw, &raw mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "CD-ROM media fd must refer to a regular file",
            ));
        }
        let byte_len = u64::try_from(st.st_size)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "CD-ROM media fd has negative size"))?;
        let sector_count = byte_len.div_ceil(CDROM_SECTOR_SIZE as u64);
        let file = File::from(fd);
        Ok(Self { file, byte_len, sector_count })
    }

    /// Underlying image file size in bytes.
    #[inline]
    pub const fn byte_len(&self) -> u64 {
        self.byte_len
    }

    /// Logical 2048-byte sector count (`ceil(byte_len / 2048)`).
    #[inline]
    pub const fn sector_count(&self) -> u64 {
        self.sector_count
    }

    /// Read `dst.len()` bytes starting at `offset` into `dst` via `FileExt::read_exact_at`,
    /// zero-padding any trailing bytes past `byte_len` (for ISOs whose size is not a 2048-byte
    /// multiple).
    pub fn read_at(&self, offset: u64, dst: &mut [u8]) -> io::Result<()> {
        if dst.is_empty() {
            return Ok(());
        }
        if offset >= self.byte_len {
            dst.fill(0);
            return Ok(());
        }
        let avail = self.byte_len - offset;
        let to_read = usize::try_from(avail.min(dst.len() as u64)).unwrap_or(dst.len());
        self.file.read_exact_at(&mut dst[..to_read], offset)?;
        if to_read < dst.len() {
            dst[to_read..].fill(0);
        }
        Ok(())
    }
}

/// One validated Physical Region Descriptor Table entry from an AHCI Command Table.
#[derive(Copy, Clone, Debug)]
pub(super) struct PrdtEntry {
    pub(super) dba: u64,
    pub(super) byte_count: usize,
    pub(super) interrupt: bool,
}

/// Outcome of writing data into guest memory across a command's PRDT.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum PrdtError {
    /// Guest PRDT entry pointed outside valid RAM or overflowed GPA arithmetic.
    HostBusDataError,
}

/// Streaming writer that scatters device-to-host bytes across a bounded list of validated
/// AHCI PRDT entries or an in-memory buffer (used by USB BOT Mass Storage) without allocating
/// unbounded guest-controlled buffers.
pub(crate) struct PrdtWriter<'a> {
    target: PrdtTarget<'a>,
    bytes_written: usize,
    transfer_cap: usize,
    saw_interrupt: bool,
}

enum PrdtTarget<'a> {
    Dma {
        mem: &'a GuestMemory,
        entries: Box<[PrdtEntry; MAX_PRDT_ENTRIES]>,
        entry_count: usize,
        cur_idx: usize,
        cur_off: usize,
    },
    Buffer {
        out: Vec<u8>,
    },
}

impl<'a> PrdtWriter<'a> {
    /// Construct an in-memory writer capped at `cap` bytes (clamped to [`MAX_ATAPI_TRANSFER_BYTES`]).
    pub(crate) fn buffer(cap: usize) -> Self {
        Self {
            target: PrdtTarget::Buffer { out: Vec::new() },
            bytes_written: 0,
            transfer_cap: cap.min(MAX_ATAPI_TRANSFER_BYTES),
            saw_interrupt: false,
        }
    }

    /// Consume an in-memory writer and return its collected response bytes.
    pub(crate) fn into_buffer(self) -> Vec<u8> {
        match self.target {
            PrdtTarget::Buffer { out } => out,
            PrdtTarget::Dma { .. } => Vec::new(),
        }
    }

    /// Parse and validate `prdtl` PRDT entries from `ctba + 0x80` in guest memory.
    ///
    /// Returns `None` if `prdtl > MAX_PRDT_ENTRIES` or if any PRDT descriptor address overflows
    /// or lies outside guest RAM.
    pub(super) fn parse(mem: &'a GuestMemory, ctba: u64, prdtl: u16) -> Option<Self> {
        let count = usize::from(prdtl);
        if count > MAX_PRDT_ENTRIES {
            return None;
        }
        let mut entries = [PrdtEntry { dba: 0, byte_count: 0, interrupt: false }; MAX_PRDT_ENTRIES];
        let prdt_base = ctba.checked_add(0x80)?;
        for (i, slot) in entries.iter_mut().take(count).enumerate() {
            let off = u64::try_from(i).ok()?.checked_mul(16)?;
            let desc_gpa = prdt_base.checked_add(off)?;
            let mut raw = [0u8; 16];
            mem.read_bytes(desc_gpa, &mut raw)?;
            // Per AHCI 1.3.1 Section 4.2.3.3, DBA bit 0 is reserved 0 (word-aligned).
            let dba_lo = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) & !1;
            let dba_hi = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
            let dbc_i = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]);
            let dba = (u64::from(dba_hi) << 32) | u64::from(dba_lo);
            let byte_count = ((dbc_i & 0x003f_ffff) as usize).checked_add(1)?;
            let interrupt = (dbc_i & (1 << 31)) != 0;
            *slot = PrdtEntry { dba, byte_count, interrupt };
        }
        Some(Self {
            target: PrdtTarget::Dma {
                mem,
                entries: Box::new(entries),
                entry_count: count,
                cur_idx: 0,
                cur_off: 0,
            },
            bytes_written: 0,
            transfer_cap: MAX_ATAPI_TRANSFER_BYTES,
            saw_interrupt: false,
        })
    }

    /// Write `data` into consecutive PRDT descriptors (or in-memory buffer), stopping cleanly if
    /// capacity runs out or reaches [`MAX_ATAPI_TRANSFER_BYTES`].
    pub(crate) fn write(&mut self, data: &[u8]) -> Result<usize, PrdtError> {
        let cap_rem = self.transfer_cap.saturating_sub(self.bytes_written);
        if cap_rem == 0 {
            return Ok(0);
        }
        match &mut self.target {
            PrdtTarget::Buffer { out } => {
                let n = data.len().min(cap_rem);
                out.extend_from_slice(&data[..n]);
                self.bytes_written += n;
                Ok(n)
            }
            PrdtTarget::Dma { mem, entries, entry_count, cur_idx, cur_off } => {
                let mut src_off = 0usize;
                while src_off < data.len() && *cur_idx < *entry_count {
                    let cap_rem = self.transfer_cap.saturating_sub(self.bytes_written);
                    if cap_rem == 0 {
                        break;
                    }
                    let entry = entries[*cur_idx];
                    let entry_rem = entry.byte_count.saturating_sub(*cur_off);
                    if entry_rem == 0 {
                        *cur_idx += 1;
                        *cur_off = 0;
                        continue;
                    }
                    let n = (data.len() - src_off).min(entry_rem).min(cap_rem);
                    let gpa = entry
                        .dba
                        .checked_add(u64::try_from(*cur_off).map_err(|_| PrdtError::HostBusDataError)?)
                        .ok_or(PrdtError::HostBusDataError)?;
                    // Also verify end address does not wrap u64.
                    let _end = gpa
                        .checked_add(u64::try_from(n).map_err(|_| PrdtError::HostBusDataError)?)
                        .ok_or(PrdtError::HostBusDataError)?;
                    mem.write_bytes(gpa, &data[src_off..src_off + n]).ok_or(PrdtError::HostBusDataError)?;

                    src_off += n;
                    *cur_off += n;
                    self.bytes_written += n;
                    if *cur_off >= entry.byte_count {
                        if entry.interrupt {
                            self.saw_interrupt = true;
                        }
                        *cur_idx += 1;
                        *cur_off = 0;
                    }
                }
                Ok(src_off)
            }
        }
    }

    /// Total bytes written across all PRDT descriptors so far (`PRDBC`).
    #[inline]
    pub(super) const fn bytes_written(&self) -> usize {
        self.bytes_written
    }

    /// Remaining byte capacity in the PRDT bounded by [`MAX_ATAPI_TRANSFER_BYTES`].
    pub(super) fn remaining_capacity(&self) -> usize {
        let cap_rem = self.transfer_cap.saturating_sub(self.bytes_written);
        match &self.target {
            PrdtTarget::Buffer { .. } => cap_rem,
            PrdtTarget::Dma { entries, entry_count, cur_idx, cur_off, .. } => {
                if cap_rem == 0 || *cur_idx >= *entry_count {
                    return 0;
                }
                let mut total = entries[*cur_idx].byte_count.saturating_sub(*cur_off);
                for entry in &entries[*cur_idx + 1..*entry_count] {
                    total = total.saturating_add(entry.byte_count);
                    if total >= cap_rem {
                        return cap_rem;
                    }
                }
                total.min(cap_rem)
            }
        }
    }

    /// Whether any completed PRDT descriptor had the Interrupt-on-Completion (`I`) bit set.
    #[inline]
    pub(super) const fn saw_interrupt(&self) -> bool {
        self.saw_interrupt
    }

    /// Snapshot the validated PRDT entries into an owned, `Send` cursor for offloaded async DMA.
    pub(super) fn into_owned(self) -> OwnedPrdt {
        match self.target {
            PrdtTarget::Dma { entries, entry_count, cur_idx, cur_off, .. } => OwnedPrdt {
                entries: entries[..entry_count].to_vec(),
                cur_idx,
                cur_off,
                bytes_written: self.bytes_written,
                transfer_cap: self.transfer_cap,
                saw_interrupt: self.saw_interrupt,
            },
            PrdtTarget::Buffer { .. } => OwnedPrdt {
                entries: Vec::new(),
                cur_idx: 0,
                cur_off: 0,
                bytes_written: self.bytes_written,
                transfer_cap: self.transfer_cap,
                saw_interrupt: false,
            },
        }
    }
}

/// Owned, `Send` PRDT scatter writer handed to the AHCI async ATAPI worker thread.
pub(super) struct OwnedPrdt {
    entries: Vec<PrdtEntry>,
    cur_idx: usize,
    cur_off: usize,
    bytes_written: usize,
    transfer_cap: usize,
    saw_interrupt: bool,
}

impl OwnedPrdt {
    /// Write `data` into consecutive validated PRDT descriptors in guest `mem`.
    pub(super) fn write(&mut self, mem: &GuestMemory, data: &[u8]) -> Result<usize, PrdtError> {
        let mut src_off = 0usize;
        while src_off < data.len() && self.cur_idx < self.entries.len() {
            let cap_rem = self.transfer_cap.saturating_sub(self.bytes_written);
            if cap_rem == 0 {
                break;
            }
            let entry = self.entries[self.cur_idx];
            let entry_rem = entry.byte_count.saturating_sub(self.cur_off);
            if entry_rem == 0 {
                self.cur_idx += 1;
                self.cur_off = 0;
                continue;
            }
            let n = (data.len() - src_off).min(entry_rem).min(cap_rem);
            let gpa = entry
                .dba
                .checked_add(u64::try_from(self.cur_off).map_err(|_| PrdtError::HostBusDataError)?)
                .ok_or(PrdtError::HostBusDataError)?;
            let _end = gpa
                .checked_add(u64::try_from(n).map_err(|_| PrdtError::HostBusDataError)?)
                .ok_or(PrdtError::HostBusDataError)?;
            mem.write_bytes(gpa, &data[src_off..src_off + n]).ok_or(PrdtError::HostBusDataError)?;

            src_off += n;
            self.cur_off += n;
            self.bytes_written += n;
            if self.cur_off >= entry.byte_count {
                if entry.interrupt {
                    self.saw_interrupt = true;
                }
                self.cur_idx += 1;
                self.cur_off = 0;
            }
        }
        Ok(src_off)
    }

    #[inline]
    pub(super) const fn bytes_written(&self) -> usize {
        self.bytes_written
    }

    #[inline]
    pub(super) const fn saw_interrupt(&self) -> bool {
        self.saw_interrupt
    }
}
