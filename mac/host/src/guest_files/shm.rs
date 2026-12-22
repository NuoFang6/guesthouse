// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Kosm-Bus BAR 4 shared-memory fast-path (`kosm-stream.shm`, Ch 2 RX ring) for drag-and-drop
//! file transfer into the guest.

use super::{
    DROP_TIMEOUT, Entry, KOSM_DROP_SPACE_WAKE_FILE, KOSM_STREAM_SHM_FILE, KOSM_STREAM_WAKE_FILE,
    NEXT_TRANSFER_ID, TransferReport,
};
use crate::guest_channel;
use crate::input_ring::{
    KOSM_BUS_RING_MAGIC, KOSM_BUS_RING_VERSION, KOSM_IRQ_ALWAYS, KOSM_IRQ_ARMED, KOSM_IRQ_FIRED, KosmRingHdr,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::fs::File;
use std::io::{BufReader, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::{Ordering, fence};
use std::time::{Duration, Instant};

const SHM_CHUNK_BYTES: usize = 1024 * 1024;

pub(super) const KOSM_STREAM_SHM_SIZE: usize = 12 * 1024 * 1024;
/// Ch 2 (`drop`) Host → Guest RX ring inside the 12 MiB `kosm-stream.shm` slice.
pub(super) const DROP_RX_HDR_OFFSET: usize = 0x35_4000;
pub(super) const DROP_RX_DATA_OFFSET: usize = 0x35_8000;
pub(super) const DROP_RX_DATA_SIZE: usize = 0x40_0000; // 4 MiB
pub(super) const DROP_RX_DATA_MASK: usize = DROP_RX_DATA_SIZE - 1;
pub(super) const DROP_CHANNEL_WAKE_BYTE: u8 = 2;

const _: () = {
    assert!(DROP_RX_DATA_SIZE.is_power_of_two());
    assert!(DROP_RX_DATA_OFFSET - DROP_RX_HDR_OFFSET == 0x4000);
    assert!(DROP_RX_DATA_OFFSET + DROP_RX_DATA_SIZE <= KOSM_STREAM_SHM_SIZE);
};

pub(super) fn c_path(path: &Path) -> Option<CString> {
    CString::new(path.as_os_str().as_bytes()).ok()
}

pub(super) struct DropShmChannel {
    base: NonNull<u8>,
    map_size: usize,
    wake_fd: OwnedFd,
    space_fd: Option<OwnedFd>,
}

impl DropShmChannel {
    pub(super) fn try_open(run_dir: &Path) -> Option<Self> {
        let shm_path = run_dir.join(KOSM_STREAM_SHM_FILE);
        let wake_path = run_dir.join(KOSM_STREAM_WAKE_FILE);
        let c_shm = c_path(&shm_path)?;
        // SAFETY: nul-terminated path; returned fd is immediately owned.
        let raw_shm =
            unsafe { libc::open(c_shm.as_ptr(), libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if raw_shm < 0 {
            return None;
        }
        let shm_fd = unsafe { OwnedFd::from_raw_fd(raw_shm) };

        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(shm_fd.as_raw_fd(), &mut st) } < 0 {
            return None;
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return None;
        }
        let file_len = usize::try_from(st.st_size).ok()?;
        let min_len = DROP_RX_DATA_OFFSET + DROP_RX_DATA_SIZE;
        if file_len < min_len {
            return None;
        }
        let map_size = file_len.min(KOSM_STREAM_SHM_SIZE);

        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                map_size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                shm_fd.as_raw_fd(),
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return None;
        }
        let base = NonNull::new(mapped.cast::<u8>())?;

        let valid = {
            // SAFETY: `map_size >= DROP_RX_DATA_OFFSET + DROP_RX_DATA_SIZE > DROP_RX_HDR_OFFSET + 512`.
            let hdr = unsafe { &*(base.as_ptr().add(DROP_RX_HDR_OFFSET) as *const KosmRingHdr) };
            hdr.magic.load(Ordering::Acquire) == KOSM_BUS_RING_MAGIC
                && hdr.version.load(Ordering::Relaxed) == KOSM_BUS_RING_VERSION
                && hdr.data_offset.load(Ordering::Relaxed) as usize
                    == (DROP_RX_DATA_OFFSET - DROP_RX_HDR_OFFSET)
                && hdr.data_size.load(Ordering::Relaxed) as usize == DROP_RX_DATA_SIZE
        };
        if !valid {
            unsafe { libc::munmap(base.as_ptr().cast(), map_size) };
            return None;
        }

        let c_wake = c_path(&wake_path)?;
        let raw_wake = unsafe {
            libc::open(
                c_wake.as_ptr(),
                libc::O_WRONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw_wake < 0 {
            unsafe { libc::munmap(base.as_ptr().cast(), map_size) };
            return None;
        }
        let wake_fd = unsafe { OwnedFd::from_raw_fd(raw_wake) };
        unsafe {
            libc::fcntl(wake_fd.as_raw_fd(), libc::F_SETNOSIGPIPE, 1);
        }

        let space_fd = c_path(&run_dir.join(KOSM_DROP_SPACE_WAKE_FILE)).and_then(|c_space| {
            let raw = unsafe {
                libc::open(
                    c_space.as_ptr(),
                    libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            (raw >= 0).then(|| unsafe { OwnedFd::from_raw_fd(raw) })
        });

        Some(Self { base, map_size, wake_fd, space_fd })
    }

    #[inline]
    fn hdr(&self) -> &KosmRingHdr {
        // SAFETY: `map_size >= DROP_RX_DATA_OFFSET + DROP_RX_DATA_SIZE`.
        unsafe { &*(self.base.as_ptr().add(DROP_RX_HDR_OFFSET) as *const KosmRingHdr) }
    }

    #[inline]
    fn data_ptr(&self) -> *mut u8 {
        // SAFETY: `map_size >= DROP_RX_DATA_OFFSET + DROP_RX_DATA_SIZE`.
        unsafe { self.base.as_ptr().add(DROP_RX_DATA_OFFSET) }
    }

    fn maybe_wake(&self) -> Result<(), String> {
        let hdr = self.hdr();
        let irq = hdr.irq_state.load(Ordering::Acquire);
        let should_wake = if irq == KOSM_IRQ_ALWAYS {
            true
        } else if irq == KOSM_IRQ_ARMED {
            hdr.irq_state
                .compare_exchange(KOSM_IRQ_ARMED, KOSM_IRQ_FIRED, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        } else {
            false
        };
        if !should_wake {
            return Ok(());
        }
        let byte = DROP_CHANNEL_WAKE_BYTE;
        // SAFETY: 1-byte stack buffer, non-blocking fd with F_SETNOSIGPIPE.
        let rc = unsafe { libc::write(self.wake_fd.as_raw_fd(), (&byte as *const u8).cast(), 1) };
        if rc == 1 {
            hdr.prod_kicks.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EAGAIN) | Some(libc::EINTR) => Ok(()),
            _ => Err(format!("Could not wake Kosm-Bus drop channel: {err}")),
        }
    }

    fn wait_for_space(
        &mut self,
        head: u64,
        deadline: Instant,
        check: &impl Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        let hdr = self.hdr();
        hdr.prod_sleeping.store(1, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        if head.wrapping_sub(hdr.tail.load(Ordering::Acquire)) < DROP_RX_DATA_SIZE as u64 {
            hdr.prod_sleeping.store(0, Ordering::Release);
            return Ok(());
        }
        if let Err(err) = self.maybe_wake() {
            hdr.prod_sleeping.store(0, Ordering::Release);
            return Err(err);
        }
        if let Err(err) = check() {
            hdr.prod_sleeping.store(0, Ordering::Release);
            return Err(err);
        }
        let now = Instant::now();
        if now >= deadline {
            hdr.prod_sleeping.store(0, Ordering::Release);
            return Err("Timed out waiting for guest to drain shared-memory drop ring.".to_owned());
        }
        let wait_ms = deadline.saturating_duration_since(now).as_millis().min(50) as i32;
        if let Some(space_fd) = self.space_fd.as_ref() {
            let mut pfd = libc::pollfd { fd: space_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            let rc = unsafe { libc::poll(&mut pfd, 1, wait_ms.max(1)) };
            if rc > 0 {
                if (pfd.revents & libc::POLLIN) != 0 {
                    let mut sink = [0u8; 64];
                    while unsafe { libc::read(space_fd.as_raw_fd(), sink.as_mut_ptr().cast(), sink.len()) }
                        > 0
                    {}
                } else if (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                    // Writer side not open yet or closed: avoid busy-spinning on POLLHUP.
                    self.space_fd = None;
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
        self.hdr().prod_sleeping.store(0, Ordering::Release);
        Ok(())
    }

    fn write_all(&mut self, data: &[u8], check: &impl Fn() -> Result<(), String>) -> Result<(), String> {
        let mut off = 0usize;
        let mut deadline = Instant::now() + DROP_TIMEOUT;
        while off < data.len() {
            check()?;
            let (head, free) = {
                let hdr = self.hdr();
                if hdr.magic.load(Ordering::Acquire) != KOSM_BUS_RING_MAGIC {
                    return Err("Kosm-Bus stream ring closed during file transfer.".to_owned());
                }
                let head = hdr.head.load(Ordering::Relaxed);
                let tail = hdr.tail.load(Ordering::Acquire);
                let used = head.wrapping_sub(tail);
                if used > DROP_RX_DATA_SIZE as u64 {
                    return Err("Kosm-Bus drop ring indices are corrupt.".to_owned());
                }
                (head, (DROP_RX_DATA_SIZE as u64 - used) as usize)
            };
            if free == 0 {
                self.hdr().prod_full.fetch_add(1, Ordering::Relaxed);
                self.wait_for_space(head, deadline, check)?;
                continue;
            }
            let n = (data.len() - off).min(free);
            let pos = (head as usize) & DROP_RX_DATA_MASK;
            let first = n.min(DROP_RX_DATA_SIZE - pos);
            let ring_data = self.data_ptr();
            // SAFETY: `[pos, pos + first)` and `[0, n - first)` lie within the free region of the
            // 4 MiB ring buffer and cannot overlap `data`.
            unsafe {
                std::ptr::copy_nonoverlapping(data.as_ptr().add(off), ring_data.add(pos), first);
                if n > first {
                    std::ptr::copy_nonoverlapping(data.as_ptr().add(off + first), ring_data, n - first);
                }
            }
            self.hdr().head.store(head.wrapping_add(n as u64), Ordering::Release);
            fence(Ordering::SeqCst);
            self.maybe_wake()?;
            off += n;
            deadline = Instant::now() + DROP_TIMEOUT;
        }
        Ok(())
    }
}

impl Drop for DropShmChannel {
    fn drop(&mut self) {
        // SAFETY: `self.base` was returned by `mmap(..., self.map_size, ...)`.
        unsafe {
            libc::munmap(self.base.as_ptr().cast(), self.map_size);
        }
    }
}

pub(super) fn transfer_files_shm(
    entries: Vec<Entry>,
    connection: &mut BufReader<UnixStream>,
    shm: &mut DropShmChannel,
    check: impl Fn() -> Result<(), String>,
) -> Result<TransferReport, String> {
    let mut sent = Vec::with_capacity(entries.len());
    let mut total_sent = 0u64;
    let mut buf = vec![0u8; SHM_CHUNK_BYTES];

    for entry in entries {
        check()?;
        let mut file =
            File::open(&entry.source).map_err(|e| format!("Cannot read {}: {e}", entry.source.display()))?;
        let tid = format!("drop-{}-{}", std::process::id(), NEXT_TRANSFER_ID.fetch_add(1, Ordering::Relaxed));
        let begin = json!({
            "op": "drop_begin",
            "id": tid,
            "name": entry.guest_name,
            "bytes": entry.bytes,
            "drop_shm": 1,
        });
        let begin_reply = guest_channel::exchange(connection, &begin)?;
        if begin_reply["ready"].as_bool() != Some(true) {
            return Err("Guest agent did not signal readiness for shared-memory drop.".to_owned());
        }

        let mut remaining = entry.bytes;
        let mut hasher = Sha256::new();
        while remaining != 0 {
            check()?;
            let n = remaining.min(SHM_CHUNK_BYTES as u64) as usize;
            let chunk = &mut buf[..n];
            file.read_exact(chunk).map_err(|e| format!("Failed reading {}: {e}", entry.source.display()))?;
            hasher.update(&*chunk);
            shm.write_all(chunk, &check)?;
            remaining -= n as u64;
        }
        let mut extra = [0u8; 1];
        match file.read(&mut extra) {
            Ok(0) => {}
            Ok(_) => return Err(format!("Dropped file grew while being sent: {}", entry.source.display())),
            Err(e) => return Err(format!("Failed reading {}: {e}", entry.source.display())),
        }

        let checksum: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let end = json!({ "op": "drop_end", "id": tid, "sha256": checksum });
        let reply = guest_channel::exchange(connection, &end)?;
        sent.push(reply["name"].as_str().map(str::to_owned).unwrap_or(entry.guest_name));
        total_sent += entry.bytes;
    }

    Ok(TransferReport { sent, bytes: total_sent })
}
