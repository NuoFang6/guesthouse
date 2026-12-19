// SPDX-License-Identifier: GPL-2.0-or-later
//! Drag-and-drop file transfer over the guest agent (`run_dir/agent.sock`), with a multi-GB/s
//! Kosm-Bus BAR 4 shared-memory fast-path (`run_dir/kosm-stream.shm`, Ch 2 RX ring) when
//! advertised by the guest (`drop_shm: 1`), and automatic fallback to binary framing
//! (`drop_bin: 1`), base64 streaming (`drop_stream: 1`), and legacy per-chunk RPC.

pub mod bundle;

use crate::guest_channel::{self, RPC_TIMEOUT};
use crate::input_ring::{
    KOSM_BUS_RING_MAGIC, KOSM_BUS_RING_VERSION, KOSM_IRQ_ALWAYS, KOSM_IRQ_ARMED, KOSM_IRQ_FIRED,
    KosmRingHdr,
};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering, fence};
use std::time::{Duration, Instant};

pub const MAX_FILES: usize = 100;
pub const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
pub const CHUNK_RAW_BYTES: usize = 48 * 1024;
const STREAM_CHUNK_BYTES: usize = 192 * 1024;
const BIN_CHUNK_BYTES: usize = 256 * 1024;
const SHM_CHUNK_BYTES: usize = 1024 * 1024;
const DROP_TIMEOUT: Duration = Duration::from_secs(60);

/// Run-dir files for the Kosm-Bus BAR 4 stream service (12 MiB slice).
pub const KOSM_STREAM_SHM_FILE: &str = "kosm-stream.shm";
pub const KOSM_STREAM_WAKE_FILE: &str = "kosm-stream.wake";
pub const KOSM_DROP_SPACE_WAKE_FILE: &str = "kosm-drop-space.wake";

const KOSM_STREAM_SHM_SIZE: usize = 12 * 1024 * 1024;
/// Ch 2 (`drop`) Host → Guest RX ring inside the 12 MiB `kosm-stream.shm` slice.
const DROP_RX_HDR_OFFSET: usize = 0x35_4000;
const DROP_RX_DATA_OFFSET: usize = 0x35_8000;
const DROP_RX_DATA_SIZE: usize = 0x40_0000; // 4 MiB
const DROP_RX_DATA_MASK: usize = DROP_RX_DATA_SIZE - 1;
const DROP_CHANNEL_WAKE_BYTE: u8 = 2;

const _: () = {
    assert!(DROP_RX_DATA_SIZE.is_power_of_two());
    assert!(DROP_RX_DATA_OFFSET - DROP_RX_HDR_OFFSET == 0x4000);
    assert!(DROP_RX_DATA_OFFSET + DROP_RX_DATA_SIZE <= KOSM_STREAM_SHM_SIZE);
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TransferReport {
    pub sent: Vec<String>,
    pub bytes: u64,
}

#[derive(Debug)]
struct Entry {
    source: PathBuf,
    guest_name: String,
    bytes: u64,
}

static NEXT_TRANSFER_ID: AtomicU64 = AtomicU64::new(1);

/// Validates a leaf filename for safe placement on a guest Desktop (Windows or Linux).
pub fn safe_guest_filename(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err("Dropped file has an empty or invalid name.".to_owned());
    }
    if trimmed.len() > 200 {
        return Err(format!("Filename is too long for the guest Desktop: {trimmed}"));
    }
    if trimmed.ends_with(['.', ' ']) {
        return Err(format!("Invalid filename for guest Desktop: {trimmed}"));
    }
    for ch in trimmed.chars() {
        if ch.is_control() || matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            return Err(format!("Filename contains unsupported character '{ch}': {trimmed}"));
        }
    }
    Ok(trimmed.to_owned())
}

fn dedup_guest_name(base: &str, used_lower: &mut HashSet<String>) -> String {
    if used_lower.insert(base.to_ascii_lowercase()) {
        return base.to_owned();
    }
    let (stem, ext) = match base.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e)),
        _ => (base, None),
    };
    for idx in 2.. {
        let candidate = match ext {
            Some(e) => format!("{stem} ({idx}).{e}"),
            None => format!("{stem} ({idx})"),
        };
        if used_lower.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    unreachable!()
}

fn walk_path(
    path: &Path,
    used_names: &mut HashSet<String>,
    total_bytes: &mut u64,
    out: &mut Vec<Entry>,
) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("Cannot inspect {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("Symlinks cannot be transferred for safety: {}", path.display()));
    }
    if meta.is_dir() {
        let mut children: Vec<PathBuf> = fs::read_dir(path)
            .map_err(|e| format!("Cannot open folder {}: {e}", path.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Cannot read folder {}: {e}", path.display()))?
            .into_iter()
            .map(|e| e.path())
            .collect();
        children.sort();
        for child in children {
            walk_path(&child, used_names, total_bytes, out)?;
        }
        return Ok(());
    }
    if !meta.is_file() {
        return Err(format!("Only regular files or folders can be dropped: {}", path.display()));
    }
    if out.len() >= MAX_FILES {
        return Err(format!("Too many files dropped at once (limit is {MAX_FILES})."));
    }
    let size = meta.len();
    *total_bytes = total_bytes.checked_add(size).ok_or_else(|| "Total dropped size overflows.".to_owned())?;
    if *total_bytes > MAX_TOTAL_BYTES {
        return Err(format!(
            "Dropped files exceed the {} MiB per-drop limit.",
            MAX_TOTAL_BYTES / (1024 * 1024)
        ));
    }
    let raw_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("Unsupported filename encoding: {}", path.display()))?;
    let safe = safe_guest_filename(raw_name)?;
    let guest_name = dedup_guest_name(&safe, used_names);
    out.push(Entry { source: path.to_path_buf(), guest_name, bytes: size });
    Ok(())
}

fn collect_entries(paths: &[PathBuf]) -> Result<Vec<Entry>, String> {
    if paths.is_empty() {
        return Err("No files were dropped.".to_owned());
    }
    let mut out = Vec::new();
    let mut used_names = HashSet::new();
    let mut total_bytes = 0u64;
    for path in paths {
        walk_path(path, &mut used_names, &mut total_bytes, &mut out)?;
    }
    if out.is_empty() {
        return Err("The dropped folder contains no files to send.".to_owned());
    }
    Ok(out)
}

/// Sends `paths` onto the guest's Desktop over `socket`.
pub fn send_files(socket: &Path, paths: &[PathBuf]) -> Result<TransferReport, String> {
    send_files_while(socket, paths, || true)
}

/// The viewer can lose focus or revoke a drop between any two agent requests.
pub fn send_files_while(
    socket: &Path,
    paths: &[PathBuf],
    allowed: impl Fn() -> bool,
) -> Result<TransferReport, String> {
    let check = || allowed().then_some(()).ok_or_else(|| "File transfer cancelled".to_owned());
    check()?;
    let entries = collect_entries(paths)?;
    let mut connection = guest_channel::connect(socket, RPC_TIMEOUT)?;
    let hello = guest_channel::exchange(&mut connection, &json!({ "op": "hello" }))?;
    if hello["drop_shm"].as_u64() == Some(1)
        && let Some(run_dir) = socket.parent()
        && let Some(mut shm) = DropShmChannel::try_open(run_dir)
    {
        connection
            .get_ref()
            .set_read_timeout(Some(DROP_TIMEOUT))
            .map_err(|e| format!("Could not set the guest transfer timeout: {e}"))?;
        let _ = connection.get_ref().set_write_timeout(Some(DROP_TIMEOUT));
        return transfer_files_shm(entries, &mut connection, &mut shm, check);
    }
    if hello["drop_bin"].as_u64() == Some(1) {
        connection
            .get_ref()
            .set_read_timeout(Some(DROP_TIMEOUT))
            .map_err(|e| format!("Could not set the guest transfer timeout: {e}"))?;
        let _ = connection.get_ref().set_write_timeout(Some(DROP_TIMEOUT));
        return transfer_files_binary(entries, &mut connection, check);
    }
    if hello["drop_stream"].as_u64() == Some(1) {
        connection
            .get_ref()
            .set_read_timeout(Some(DROP_TIMEOUT))
            .map_err(|e| format!("Could not set the guest transfer timeout: {e}"))?;
        return transfer_files(entries, true, |request, _| {
            check()?;
            guest_channel::exchange(&mut connection, request)
        });
    }

    drop(connection);
    transfer_files(entries, false, |request, timeout| {
        check()?;
        guest_channel::call(socket, request, timeout)
    })
}

fn c_path(path: &Path) -> Option<CString> {
    CString::new(path.as_os_str().as_bytes()).ok()
}

struct DropShmChannel {
    base: NonNull<u8>,
    map_size: usize,
    wake_fd: OwnedFd,
    space_fd: Option<OwnedFd>,
}

impl DropShmChannel {
    fn try_open(run_dir: &Path) -> Option<Self> {
        let shm_path = run_dir.join(KOSM_STREAM_SHM_FILE);
        let wake_path = run_dir.join(KOSM_STREAM_WAKE_FILE);
        let c_shm = c_path(&shm_path)?;
        // SAFETY: nul-terminated path; returned fd is immediately owned.
        let raw_shm = unsafe { libc::open(c_shm.as_ptr(), libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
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
                    while unsafe {
                        libc::read(space_fd.as_raw_fd(), sink.as_mut_ptr().cast(), sink.len())
                    } > 0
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

fn transfer_files_shm(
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

fn transfer_files_binary(
    entries: Vec<Entry>,
    connection: &mut BufReader<UnixStream>,
    check: impl Fn() -> Result<(), String>,
) -> Result<TransferReport, String> {
    let mut sent = Vec::with_capacity(entries.len());
    let mut total_sent = 0u64;
    let mut frame = vec![0u8; 4 + BIN_CHUNK_BYTES];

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
            "drop_bin": 1,
        });
        guest_channel::exchange(connection, &begin)?;

        let mut remaining = entry.bytes;
        let mut hasher = Sha256::new();
        while remaining != 0 {
            if let Err(err) = check() {
                let _ = connection.get_mut().write_all(&0u32.to_le_bytes());
                let _ = connection.get_mut().flush();
                return Err(err);
            }
            let n = remaining.min(BIN_CHUNK_BYTES as u64) as usize;
            let payload = &mut frame[4..4 + n];
            if let Err(e) = file.read_exact(payload) {
                let _ = connection.get_mut().write_all(&0u32.to_le_bytes());
                let _ = connection.get_mut().flush();
                return Err(format!("Failed reading {}: {e}", entry.source.display()));
            }
            hasher.update(&*payload);
            frame[..4].copy_from_slice(&(n as u32).to_le_bytes());
            connection
                .get_mut()
                .write_all(&frame[..4 + n])
                .map_err(|e| format!("Could not send dropped file chunk to guest agent: {e}"))?;
            remaining -= n as u64;
        }
        let mut extra = [0u8; 1];
        match file.read(&mut extra) {
            Ok(0) => {}
            Ok(_) => {
                let _ = connection.get_mut().write_all(&0u32.to_le_bytes());
                let _ = connection.get_mut().flush();
                return Err(format!("Dropped file grew while being sent: {}", entry.source.display()));
            }
            Err(e) => {
                let _ = connection.get_mut().write_all(&0u32.to_le_bytes());
                let _ = connection.get_mut().flush();
                return Err(format!("Failed reading {}: {e}", entry.source.display()));
            }
        }
        connection
            .get_mut()
            .write_all(&0u32.to_le_bytes())
            .map_err(|e| format!("Could not terminate binary file transfer: {e}"))?;

        let checksum: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let end = json!({ "op": "drop_end", "id": tid, "sha256": checksum });
        let reply = guest_channel::exchange(connection, &end)?;
        sent.push(reply["name"].as_str().map(str::to_owned).unwrap_or(entry.guest_name));
        total_sent += entry.bytes;
    }

    Ok(TransferReport { sent, bytes: total_sent })
}

fn transfer_files(
    entries: Vec<Entry>,
    stream: bool,
    mut exchange: impl FnMut(&Value, Duration) -> Result<Value, String>,
) -> Result<TransferReport, String> {
    let mut sent = Vec::with_capacity(entries.len());
    let mut total_sent = 0u64;
    let mut buf = vec![0u8; if stream { STREAM_CHUNK_BYTES } else { CHUNK_RAW_BYTES }];

    for entry in entries {
        let mut file =
            File::open(&entry.source).map_err(|e| format!("Cannot read {}: {e}", entry.source.display()))?;
        let tid = format!("drop-{}-{}", std::process::id(), NEXT_TRANSFER_ID.fetch_add(1, Ordering::Relaxed));
        let mut begin = json!({ "op": "drop_begin", "id": tid, "name": entry.guest_name });
        if stream {
            begin["bytes"] = json!(entry.bytes);
        }
        exchange(&begin, RPC_TIMEOUT)?;

        let mut remaining = entry.bytes;
        let mut hasher = Sha256::new();
        while remaining != 0 {
            let n = remaining.min(buf.len() as u64) as usize;
            let chunk = &mut buf[..n];
            file.read_exact(chunk).map_err(|e| format!("Failed reading {}: {e}", entry.source.display()))?;
            if stream {
                hasher.update(&*chunk);
            }
            exchange(&json!({ "op": "drop_chunk", "id": tid, "data": encode_base64(chunk) }), DROP_TIMEOUT)?;
            remaining -= n as u64;
        }
        if file.read(&mut buf[..1]).map_err(|e| format!("Failed reading {}: {e}", entry.source.display()))?
            != 0
        {
            return Err(format!("Dropped file grew while being sent: {}", entry.source.display()));
        }
        let mut end = json!({ "op": "drop_end", "id": tid });
        if stream {
            let checksum: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
            end["sha256"] = json!(checksum);
        }
        let reply = exchange(&end, DROP_TIMEOUT)?;
        sent.push(reply["name"].as_str().map(str::to_owned).unwrap_or(entry.guest_name));
        total_sent += entry.bytes;
    }

    Ok(TransferReport { sent, bytes: total_sent })
}

pub(crate) fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((triple >> 6) & 0x3f) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(triple & 0x3f) as usize] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::symlink;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::thread;

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch() -> Scratch {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gh-gfiles-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn decode_base64(s: &str) -> Vec<u8> {
        let val = |c: u8| match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => 0,
        };
        let bytes = s.as_bytes();
        let mut out = Vec::new();
        for chunk in bytes.as_chunks::<4>().0 {
            let triple = ((val(chunk[0]) as u32) << 18)
                | ((val(chunk[1]) as u32) << 12)
                | ((val(chunk[2]) as u32) << 6)
                | (val(chunk[3]) as u32);
            out.push((triple >> 16) as u8);
            if chunk[2] != b'=' {
                out.push((triple >> 8) as u8);
            }
            if chunk[3] != b'=' {
                out.push(triple as u8);
            }
        }
        out
    }

    #[test]
    fn disabled_desktop_drop_never_opens_the_source_or_agent() {
        let path = Path::new("absent");
        assert_eq!(send_files_while(path, &[path.into()], || false).unwrap_err(), "File transfer cancelled");
    }

    #[test]
    fn filename_validation_and_base64_round_trip() {
        assert_eq!(safe_guest_filename("notes.txt").unwrap(), "notes.txt");
        assert!(safe_guest_filename("").is_err());
        assert!(safe_guest_filename("..").is_err());
        assert!(safe_guest_filename("bad:name.txt").is_err());
        assert!(safe_guest_filename("trailing.").is_err());
        let sample = b"Hello Guesthouse guest transfer!";
        assert_eq!(decode_base64(&encode_base64(sample)), sample);
    }

    #[test]
    fn sends_multi_chunk_files_and_dedups_folder_collisions_without_following_symlinks() {
        let dir = scratch();
        let sock = dir.0.join("agent.sock");
        let a_dir = dir.0.join("a");
        let b_dir = dir.0.join("b");
        fs::create_dir_all(&a_dir).unwrap();
        fs::create_dir_all(&b_dir).unwrap();
        let payload = vec![b'X'; CHUNK_RAW_BYTES + 513];
        fs::write(a_dir.join("note.txt"), &payload).unwrap();
        fs::write(b_dir.join("note.txt"), b"second copy").unwrap();

        let sym = dir.0.join("link.txt");
        symlink(a_dir.join("note.txt"), &sym).unwrap();
        assert!(send_files(&sock, &[sym]).unwrap_err().contains("Symlinks"));

        let listener = UnixListener::bind(&sock).unwrap();
        let received = thread::spawn(move || {
            let mut active: HashMap<String, (String, Vec<u8>)> = HashMap::new();
            let mut finished: Vec<(String, Vec<u8>)> = Vec::new();
            for stream in listener.incoming().flatten() {
                let mut line = String::new();
                let mut reader = BufReader::new(stream);
                reader.read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                match req["op"].as_str().unwrap() {
                    "hello" => {
                        writeln!(reader.get_mut(), r#"{{"ok":true,"guest":"linux","version":2}}"#).unwrap();
                        // Let the host set its read timeout and take the reply before we close.
                        assert!(reader.fill_buf().unwrap().is_empty());
                        continue;
                    }
                    "drop_begin" => {
                        assert!(req.get("bytes").is_none());
                        active.insert(
                            req["id"].as_str().unwrap().to_owned(),
                            (req["name"].as_str().unwrap().to_owned(), Vec::new()),
                        );
                    }
                    "drop_chunk" => {
                        let data = decode_base64(req["data"].as_str().unwrap());
                        assert!(data.len() <= CHUNK_RAW_BYTES);
                        active.get_mut(req["id"].as_str().unwrap()).unwrap().1.extend(data);
                    }
                    "drop_end" => {
                        assert!(req.get("sha256").is_none());
                        let done = active.remove(req["id"].as_str().unwrap()).unwrap();
                        finished.push(done);
                    }
                    op => panic!("unexpected operation: {op}"),
                }
                writeln!(reader.get_mut(), r#"{{"ok":true}}"#).unwrap();
                assert!(reader.fill_buf().unwrap().is_empty());
                if finished.len() == 2 {
                    break;
                }
            }
            finished
        });

        let report = send_files(&sock, &[a_dir, b_dir]).unwrap();
        assert_eq!(report.sent, vec!["note.txt", "note (2).txt"]);
        assert_eq!(report.bytes as usize, payload.len() + b"second copy".len());
        let done = received.join().unwrap();
        assert_eq!(done[0].0, "note.txt");
        assert_eq!(done[0].1, payload);
        assert_eq!(done[1].0, "note (2).txt");
        assert_eq!(done[1].1, b"second copy");
    }

    #[test]
    fn streams_all_files_on_the_hello_connection_with_sizes_and_checksums() {
        let dir = scratch();
        let sock = dir.0.join("agent.sock");
        let paths = [dir.0.join("data.bin"), dir.0.join("empty")];
        let data: Vec<u8> = (0..STREAM_CHUNK_BYTES * 2 + 17).map(|i| (i % 251) as u8).collect();
        fs::write(&paths[0], &data).unwrap();
        fs::write(&paths[1], []).unwrap();
        let expected = [data, Vec::new()];
        let bytes = expected[0].len();
        let listener = UnixListener::bind(&sock).unwrap();
        let helper = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let (req, stream) = receive(&mut reader);
            assert_eq!(req, json!({"op":"hello"}));
            writeln!(stream, r#"{{"ok":true,"guest":"linux","version":4,"drop_stream":1}}"#).unwrap();
            let digests = [
                "8141bc5d3c59f47710c85160191cd4ed4a158eb8e4dba755babddfe19e58bd28",
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ];
            for ((file, name), digest) in expected.iter().zip(["data (2).bin", "empty"]).zip(digests) {
                let (req, stream) = receive(&mut reader);
                assert_eq!(req["op"], "drop_begin");
                assert_eq!(req["bytes"], file.len());
                let id = req["id"].clone();
                writeln!(stream, r#"{{"ok":true}}"#).unwrap();
                for chunk in file.chunks(STREAM_CHUNK_BYTES) {
                    let (req, stream) = receive(&mut reader);
                    assert_eq!(req["op"], "drop_chunk");
                    assert_eq!(req["id"], id);
                    assert_eq!(decode_base64(req["data"].as_str().unwrap()), chunk);
                    writeln!(stream, r#"{{"ok":true}}"#).unwrap();
                }
                let (req, stream) = receive(&mut reader);
                assert_eq!(req["op"], "drop_end");
                assert_eq!(req["id"], id);
                assert_eq!(req["sha256"], digest);
                writeln!(stream, "{}", json!({"ok":true,"name":name})).unwrap();
            }
            // Keep the shared port open until the host has taken the last reply.
            assert!(reader.fill_buf().unwrap().is_empty());
        });
        let report = send_files(&sock, &paths).unwrap();
        assert_eq!(report.sent, ["data (2).bin", "empty"]);
        assert_eq!(report.bytes, bytes as u64);
        helper.join().unwrap();
    }

    fn receive(stream: &mut BufReader<UnixStream>) -> (Value, &mut UnixStream) {
        let mut line = String::new();
        stream.read_line(&mut line).unwrap();
        (serde_json::from_str(&line).unwrap(), stream.get_mut())
    }

    #[test]
    fn mid_file_disconnect_reports_failure() {
        let dir = scratch();
        let sock = dir.0.join("agent.sock");
        let path = dir.0.join("data");
        fs::write(&path, vec![1; STREAM_CHUNK_BYTES + 1]).unwrap();
        let listener = UnixListener::bind(&sock).unwrap();
        let helper = thread::spawn(move || {
            let mut reader = BufReader::new(listener.accept().unwrap().0);
            let (_, stream) = receive(&mut reader);
            writeln!(stream, r#"{{"ok":true,"drop_stream":1}}"#).unwrap();
            let (begin, stream) = receive(&mut reader);
            assert_eq!(begin["bytes"], STREAM_CHUNK_BYTES + 1);
            writeln!(stream, r#"{{"ok":true}}"#).unwrap();
            let (chunk, _) = receive(&mut reader);
            assert_eq!(chunk["op"], "drop_chunk");
            // Lose the guest after the first chunk, before the file can be committed.
        });
        assert!(send_files(&sock, &[path]).is_err());
        helper.join().unwrap();
    }

    #[test]
    fn streams_binary_chunks_without_base64_when_drop_bin_advertised() {
        let dir = scratch();
        let sock = dir.0.join("agent.sock");
        let paths = [dir.0.join("bin.dat"), dir.0.join("empty")];
        let data: Vec<u8> = (0..BIN_CHUNK_BYTES * 2 + 137).map(|i| (i % 251) as u8).collect();
        fs::write(&paths[0], &data).unwrap();
        fs::write(&paths[1], []).unwrap();
        let expected = [data.clone(), Vec::new()];
        let expected_sha: [String; 2] = [
            Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect(),
            Sha256::digest([]).iter().map(|b| format!("{b:02x}")).collect(),
        ];

        let listener = UnixListener::bind(&sock).unwrap();
        let helper = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let (req, stream) = receive(&mut reader);
            assert_eq!(req, json!({"op":"hello"}));
            writeln!(stream, r#"{{"ok":true,"guest":"linux","version":5,"drop_stream":1,"drop_bin":1}}"#)
                .unwrap();
            for ((file, name), digest) in expected.iter().zip(["bin (2).dat", "empty"]).zip(expected_sha) {
                let (req, stream) = receive(&mut reader);
                assert_eq!(req["op"], "drop_begin");
                assert_eq!(req["drop_bin"], 1);
                assert_eq!(req["bytes"], file.len());
                let id = req["id"].clone();
                writeln!(stream, r#"{{"ok":true}}"#).unwrap();

                let mut got = Vec::new();
                loop {
                    let mut hdr = [0u8; 4];
                    reader.read_exact(&mut hdr).unwrap();
                    let clen = u32::from_le_bytes(hdr) as usize;
                    if clen == 0 {
                        break;
                    }
                    assert!(clen <= BIN_CHUNK_BYTES);
                    let mut chunk = vec![0u8; clen];
                    reader.read_exact(&mut chunk).unwrap();
                    got.extend_from_slice(&chunk);
                }
                assert_eq!(&got, file);

                let (req, stream) = receive(&mut reader);
                assert_eq!(req["op"], "drop_end");
                assert_eq!(req["id"], id);
                assert_eq!(req["sha256"], digest);
                writeln!(stream, "{}", json!({"ok":true,"name":name})).unwrap();
            }
            assert!(reader.fill_buf().unwrap().is_empty());
        });

        let report = send_files(&sock, &paths).unwrap();
        assert_eq!(report.sent, ["bin (2).dat", "empty"]);
        assert_eq!(report.bytes, data.len() as u64);
        helper.join().unwrap();
    }

    #[test]
    fn binary_drop_sends_zero_sentinel_when_cancelled_mid_file() {
        let dir = scratch();
        let sock = dir.0.join("agent.sock");
        let path = dir.0.join("big.bin");
        fs::write(&path, vec![0x5a; BIN_CHUNK_BYTES * 2 + 19]).unwrap();
        let listener = UnixListener::bind(&sock).unwrap();
        let helper = thread::spawn(move || {
            let mut reader = BufReader::new(listener.accept().unwrap().0);
            let (_, stream) = receive(&mut reader);
            writeln!(stream, r#"{{"ok":true,"drop_stream":1,"drop_bin":1}}"#).unwrap();
            let (begin, stream) = receive(&mut reader);
            assert_eq!(begin["drop_bin"], 1);
            writeln!(stream, r#"{{"ok":true}}"#).unwrap();
            let mut hdr = [0u8; 4];
            reader.read_exact(&mut hdr).unwrap();
            let first = u32::from_le_bytes(hdr) as usize;
            assert_eq!(first, BIN_CHUNK_BYTES);
            let mut discard = vec![0u8; first];
            reader.read_exact(&mut discard).unwrap();
            reader.read_exact(&mut hdr).unwrap();
            assert_eq!(u32::from_le_bytes(hdr), 0, "cancellation must emit 0-length terminator");
        });
        let calls = AtomicU64::new(0);
        let err = send_files_while(&sock, &[path], || calls.fetch_add(1, Ordering::Relaxed) < 3).unwrap_err();
        assert_eq!(err, "File transfer cancelled");
        helper.join().unwrap();
    }

    #[test]
    fn streams_files_over_kosm_bus_shm_with_wrap_around_and_backpressure() {
        let dir = scratch();
        let sock = dir.0.join("agent.sock");
        let shm_path = dir.0.join(KOSM_STREAM_SHM_FILE);
        let wake_path = dir.0.join(KOSM_STREAM_WAKE_FILE);
        let space_path = dir.0.join(KOSM_DROP_SPACE_WAKE_FILE);

        // Create 12 MiB kosm-stream.shm and initialize Ch 2 RX ring header at +0x35_4000.
        let shm_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&shm_path)
            .unwrap();
        shm_file.set_len(KOSM_STREAM_SHM_SIZE as u64).unwrap();
        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                KOSM_STREAM_SHM_SIZE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                shm_file.as_raw_fd(),
                0,
            )
        };
        assert_ne!(mapped, libc::MAP_FAILED);
        let base_addr = mapped as usize;
        let hdr = unsafe { &*((base_addr + DROP_RX_HDR_OFFSET) as *const KosmRingHdr) };
        hdr.version.store(KOSM_BUS_RING_VERSION, Ordering::Relaxed);
        hdr.service_id.store(4, Ordering::Relaxed);
        hdr.data_offset.store((DROP_RX_DATA_OFFSET - DROP_RX_HDR_OFFSET) as u32, Ordering::Relaxed);
        hdr.data_size.store(DROP_RX_DATA_SIZE as u32, Ordering::Relaxed);
        hdr.irq_state.store(KOSM_IRQ_ARMED, Ordering::Relaxed);
        hdr.magic.store(KOSM_BUS_RING_MAGIC, Ordering::Release);

        // Create wake FIFOs (open O_RDWR so neither end blocks on open).
        let c_wake = c_path(&wake_path).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_wake.as_ptr(), 0o600) }, 0);
        let raw_wake = unsafe {
            libc::open(c_wake.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC)
        };
        assert!(raw_wake >= 0);
        let wake_rx = unsafe { OwnedFd::from_raw_fd(raw_wake) };

        let c_space = c_path(&space_path).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_space.as_ptr(), 0o600) }, 0);
        let raw_space = unsafe {
            libc::open(c_space.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC)
        };
        assert!(raw_space >= 0);
        let space_tx = unsafe { OwnedFd::from_raw_fd(raw_space) };

        // 5.2 MiB file (> 4 MiB ring -> exercises wrap-around + full-ring backpressure) + 0-byte file.
        let big_len = DROP_RX_DATA_SIZE + 1_234_567;
        let big_data: Vec<u8> = (0..big_len).map(|i| ((i.wrapping_mul(31) ^ (i >> 8)) & 0xff) as u8).collect();
        let big_sha: String = Sha256::digest(&big_data).iter().map(|b| format!("{b:02x}")).collect();
        let empty_sha: String = Sha256::digest([]).iter().map(|b| format!("{b:02x}")).collect();
        let paths = [dir.0.join("big.bin"), dir.0.join("empty.bin")];
        fs::write(&paths[0], &big_data).unwrap();
        fs::write(&paths[1], []).unwrap();

        let expected_big = big_data.clone();
        let listener = UnixListener::bind(&sock).unwrap();
        let helper = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let (req, stream) = receive(&mut reader);
            assert_eq!(req, json!({"op":"hello"}));
            writeln!(
                stream,
                r#"{{"ok":true,"guest":"linux","version":6,"drop_stream":1,"drop_bin":1,"drop_shm":1}}"#
            )
            .unwrap();

            let hdr = unsafe { &*((base_addr + DROP_RX_HDR_OFFSET) as *const KosmRingHdr) };
            let ring_data = (base_addr + DROP_RX_DATA_OFFSET) as *const u8;
            let mut saw_ch2_wake = false;

            for (expected, name, digest) in [
                (expected_big.as_slice(), "big.bin", big_sha.as_str()),
                (&[][..], "empty.bin", empty_sha.as_str()),
            ] {
                let (req, stream) = receive(&mut reader);
                assert_eq!(req["op"], "drop_begin");
                assert_eq!(req["drop_shm"], 1);
                assert_eq!(req["bytes"], expected.len());
                let id = req["id"].clone();
                writeln!(stream, r#"{{"ok":true,"ready":true}}"#).unwrap();

                let mut got = Vec::with_capacity(expected.len());
                while got.len() < expected.len() {
                    let mut pfd = libc::pollfd {
                        fd: wake_rx.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let head = hdr.head.load(Ordering::Acquire);
                    let tail = hdr.tail.load(Ordering::Relaxed);
                    if head == tail {
                        hdr.irq_state.store(KOSM_IRQ_ARMED, Ordering::Release);
                        fence(Ordering::SeqCst);
                        if hdr.head.load(Ordering::Acquire) == tail {
                            unsafe { libc::poll(&mut pfd, 1, 50) };
                        }
                    }
                    let mut wb = [0u8; 32];
                    loop {
                        let n = unsafe {
                            libc::read(wake_rx.as_raw_fd(), wb.as_mut_ptr().cast(), wb.len())
                        };
                        if n > 0 {
                            for &b in &wb[..n as usize] {
                                assert_eq!(b, DROP_CHANNEL_WAKE_BYTE);
                                saw_ch2_wake = true;
                            }
                        } else {
                            break;
                        }
                    }
                    let head = hdr.head.load(Ordering::Acquire);
                    let tail = hdr.tail.load(Ordering::Relaxed);
                    let avail = head.wrapping_sub(tail) as usize;
                    if avail > 0 {
                        let take = avail.min(expected.len() - got.len());
                        let pos = (tail as usize) & DROP_RX_DATA_MASK;
                        let first = take.min(DROP_RX_DATA_SIZE - pos);
                        let start = got.len();
                        got.resize(start + take, 0);
                        unsafe {
                            std::ptr::copy_nonoverlapping(ring_data.add(pos), got.as_mut_ptr().add(start), first);
                            if take > first {
                                std::ptr::copy_nonoverlapping(ring_data, got.as_mut_ptr().add(start + first), take - first);
                            }
                        }
                        hdr.tail.store(tail.wrapping_add(take as u64), Ordering::Release);
                        fence(Ordering::SeqCst);
                        if hdr.prod_sleeping.load(Ordering::Acquire) != 0 {
                            let one = 1u8;
                            unsafe {
                                libc::write(space_tx.as_raw_fd(), (&one as *const u8).cast(), 1);
                            }
                        }
                    }
                }
                assert_eq!(got.len(), expected.len());
                assert_eq!(got, expected);

                let (req, stream) = receive(&mut reader);
                assert_eq!(req["op"], "drop_end");
                assert_eq!(req["id"], id);
                assert_eq!(req["sha256"], digest);
                writeln!(stream, "{}", json!({"ok":true,"name":name})).unwrap();
            }
            assert!(saw_ch2_wake, "must receive channel-2 wake byte on kosm-stream.wake");
            assert!(reader.fill_buf().unwrap().is_empty());
        });

        let report = send_files(&sock, &paths).unwrap();
        assert_eq!(report.sent, ["big.bin", "empty.bin"]);
        assert_eq!(report.bytes, big_len as u64);
        helper.join().unwrap();
        unsafe { libc::munmap(mapped, KOSM_STREAM_SHM_SIZE) };
    }

    #[test]
    fn falls_back_to_drop_bin_when_kosm_stream_shm_is_absent() {
        let dir = scratch();
        let sock = dir.0.join("agent.sock");
        let path = dir.0.join("fallback.bin");
        let payload = b"fallback over unix socket binary framing";
        let digest: String = Sha256::digest(payload).iter().map(|b| format!("{b:02x}")).collect();
        fs::write(&path, payload).unwrap();

        let listener = UnixListener::bind(&sock).unwrap();
        let helper = thread::spawn(move || {
            let mut reader = BufReader::new(listener.accept().unwrap().0);
            let (_, stream) = receive(&mut reader);
            writeln!(
                stream,
                r#"{{"ok":true,"guest":"linux","version":6,"drop_stream":1,"drop_bin":1,"drop_shm":1}}"#
            )
            .unwrap();
            let (begin, stream) = receive(&mut reader);
            assert_eq!(begin["op"], "drop_begin");
            assert_eq!(begin["drop_bin"], 1);
            assert!(begin.get("drop_shm").is_none());
            writeln!(stream, r#"{{"ok":true}}"#).unwrap();

            let mut hdr = [0u8; 4];
            reader.read_exact(&mut hdr).unwrap();
            let len = u32::from_le_bytes(hdr) as usize;
            let mut data = vec![0u8; len];
            reader.read_exact(&mut data).unwrap();
            assert_eq!(data, payload);
            reader.read_exact(&mut hdr).unwrap();
            assert_eq!(u32::from_le_bytes(hdr), 0);

            let (end, stream) = receive(&mut reader);
            assert_eq!(end["op"], "drop_end");
            assert_eq!(end["sha256"], digest);
            writeln!(stream, r#"{{"ok":true,"name":"fallback.bin"}}"#).unwrap();
            assert!(reader.fill_buf().unwrap().is_empty());
        });

        let report = send_files(&sock, &[path]).unwrap();
        assert_eq!(report.sent, ["fallback.bin"]);
        assert_eq!(report.bytes, payload.len() as u64);
        helper.join().unwrap();
    }
}
