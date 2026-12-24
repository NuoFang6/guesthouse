// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Lock-free shared-memory SPSC binary input ring writer for both:
//! 1. **Kosm-Bus Direct BAR 4** (`<run_dir>/kosm-input.shm` + `<run_dir>/kosm-input.wake`, preferred):
//!    512-byte `KosmRingHdr` (`"KRNG"`, `service_id = 2`, `desc_offset = 4096`, 64-bit `head`/`tail`,
//!    3-state `irq_state` `ALWAYS`/`ARMED`/`FIRED`, and `svc_state` capabilities at offset 384).
//! 2. **Legacy QEMU `guesthouse-input-ring`** (`<run_dir>/input.ring` + `<run_dir>/input.wake`):
//!    Matches `include/ui/kosm-input-ring.h` (qemu/mac/patches/0031-kosm-input.patch) with `"KINP"`.
//!
//! Both formats carry identical 16-byte `RingEvent` entries at offset 4096.

mod proto;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;

pub use proto::*;

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, Ordering, fence};
use std::time::{Duration, Instant};

const FLOCK_RETRY_TIMEOUT: Duration = Duration::from_millis(10);
const FLOCK_RETRY_SLEEP: Duration = Duration::from_micros(250);

/// Advisory `flock(LOCK_EX | LOCK_NB)` RAII guard serializing concurrent host producers (e.g.
/// `guesthouse-screen` and `guesthouse-vmm`) appending batches to `kosm-input.shm` with a bounded
/// retry so a stalled peer can never deadlock the caller.
struct FlockGuard {
    fd: RawFd,
}

impl FlockGuard {
    fn lock_exclusive(fd: RawFd) -> io::Result<Self> {
        let deadline = Instant::now() + FLOCK_RETRY_TIMEOUT;
        loop {
            // SAFETY: `fd` is an open file descriptor owned by `InputRingWriter`.
            if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(Self { fd });
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            if err.kind() == io::ErrorKind::WouldBlock {
                let now = Instant::now();
                if now >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "timed out waiting for input ring flock",
                    ));
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(FLOCK_RETRY_SLEEP.min(remaining));
                continue;
            }
            return Err(err);
        }
    }
}

impl Drop for FlockGuard {
    fn drop(&mut self) {
        loop {
            // SAFETY: `self.fd` was exclusively locked by this guard and remains open.
            if unsafe { libc::flock(self.fd, libc::LOCK_UN) } == 0 {
                break;
            }
            if io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                break;
            }
        }
    }
}

/// Derives `<run_dir>/input.ring` from a standard `<run_dir>/input.sock` QMP path.
pub fn ring_path_for_qmp(qmp_path: &Path) -> Option<PathBuf> {
    if qmp_path.file_name().and_then(|n| n.to_str()) == Some(crate::launch::INPUT_SOCKET_FILE) {
        Some(qmp_path.with_file_name(crate::launch::INPUT_RING_FILE))
    } else {
        None
    }
}

/// Derives the sibling Kosm-Bus `<run_dir>/kosm-input.shm` path when given `<run_dir>/input.ring`.
pub fn kosm_bus_shm_path_for(ring_path: &Path) -> Option<PathBuf> {
    if ring_path.file_name().and_then(|n| n.to_str()) == Some(crate::launch::INPUT_RING_FILE) {
        Some(ring_path.with_file_name(KOSM_BUS_INPUT_SHM_FILE))
    } else {
        None
    }
}

/// Derives `<path>.wake` (replacing a `.ring` or `.shm` extension when present).
pub fn wake_path_for_ring(ring_path: &Path) -> PathBuf {
    if matches!(ring_path.extension().and_then(|e| e.to_str()), Some("ring" | "shm")) {
        ring_path.with_extension("wake")
    } else {
        let mut os = ring_path.as_os_str().to_os_string();
        os.push(".wake");
        PathBuf::from(os)
    }
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains nul"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RingFormat {
    Legacy,
    KosmBus,
}

/// Producer handle to either Kosm-Bus Direct BAR 4 (`kosm-input.shm`) or legacy QEMU
/// `guesthouse-input-ring` (`input.ring`).
pub struct InputRingWriter {
    format: RingFormat,
    base: NonNull<u8>,
    map_size: usize,
    desc_offset: usize,
    capacity: u32,
    mask: u32,
    generation: u64,
    epoch: u32,
    qemu_pid: u32,
    dev: u64,
    ino: u64,
    ring_path: PathBuf,
    ring_fd: OwnedFd,
    wake_fd: OwnedFd,
    seq: u32,
}

// SAFETY: `InputRingWriter` owns its mmap and fd exclusively; concurrent access is serialized by `&mut self`.
unsafe impl Send for InputRingWriter {}

impl InputRingWriter {
    /// Opens an existing input ring at `ring_path` and its sibling wake FIFO.
    ///
    /// When `ring_path` names `<run_dir>/input.ring`, prefers the Kosm-Bus Direct BAR 4 ring
    /// `<run_dir>/kosm-input.shm` + `<run_dir>/kosm-input.wake` if present and valid, falling back
    /// seamlessly to legacy `input.ring`.
    pub fn open(ring_path: &Path) -> io::Result<Self> {
        if let Some(shm_path) = kosm_bus_shm_path_for(ring_path)
            && let Ok(writer) = Self::open_with_wake(&shm_path, &wake_path_for_ring(&shm_path))
        {
            return Ok(writer);
        }
        Self::open_with_wake(ring_path, &wake_path_for_ring(ring_path))
    }

    /// Opens the preferred input ring in the same run folder as `qmp_path` (`kosm-input.shm` first,
    /// then legacy `input.ring`).
    pub fn open_for_qmp(qmp_path: &Path) -> io::Result<Self> {
        let ring_path = ring_path_for_qmp(qmp_path)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not an input QMP socket path"))?;
        Self::open(&ring_path)
    }

    pub fn open_with_wake(ring_path: &Path, wake_path: &Path) -> io::Result<Self> {
        let c_ring = c_path(ring_path)?;
        // SAFETY: `c_ring` is nul-terminated; fd is wrapped immediately in OwnedFd on success.
        let raw_fd =
            unsafe { libc::open(c_ring.as_ptr(), libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if raw_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let ring_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(ring_fd.as_raw_fd(), &mut st) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "input ring is not a regular file"));
        }
        let file_len = usize::try_from(st.st_size)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "negative ring file size"))?;
        if file_len < KOSM_INPUT_HEADER_SIZE {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "input ring shorter than header"));
        }

        // Map the header page first to detect format and validate declared capacity.
        let hdr_ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                KOSM_INPUT_HEADER_SIZE,
                libc::PROT_READ,
                libc::MAP_SHARED,
                ring_fd.as_raw_fd(),
                0,
            )
        };
        if hdr_ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let probe_res = {
            // SAFETY: `hdr_ptr` is page-aligned and mapped for KOSM_INPUT_HEADER_SIZE bytes.
            let magic = unsafe { &*(hdr_ptr as *const AtomicU32) }.load(Ordering::Acquire);
            if magic == KOSM_BUS_RING_MAGIC {
                let hdr = unsafe { &*(hdr_ptr as *const KosmRingHdr) };
                validate_kosm_bus_header(hdr, file_len)
                    .map(|(cap, desc_offset)| (RingFormat::KosmBus, cap, desc_offset))
            } else {
                let hdr = unsafe { &*(hdr_ptr as *const RingHeader) };
                validate_header(hdr, file_len).map(|cap| (RingFormat::Legacy, cap, KOSM_INPUT_HEADER_SIZE))
            }
        };
        unsafe { libc::munmap(hdr_ptr, KOSM_INPUT_HEADER_SIZE) };
        let (format, capacity, desc_offset) = probe_res?;
        let map_size = desc_offset + (capacity as usize) * KOSM_INPUT_ENTRY_SIZE;

        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                map_size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                ring_fd.as_raw_fd(),
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let base = NonNull::new(mapped.cast::<u8>()).ok_or_else(|| io::Error::other("mmap returned null"))?;

        // Open wake FIFO non-blocking with F_SETNOSIGPIPE so a dead QEMU yields EPIPE instead of SIGPIPE.
        let c_wake = c_path(wake_path)?;
        let raw_wake = unsafe {
            libc::open(
                c_wake.as_ptr(),
                libc::O_WRONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw_wake < 0 {
            let err = io::Error::last_os_error();
            unsafe { libc::munmap(base.as_ptr().cast(), map_size) };
            return Err(err);
        }
        let wake_fd = unsafe { OwnedFd::from_raw_fd(raw_wake) };
        unsafe {
            libc::fcntl(wake_fd.as_raw_fd(), libc::F_SETNOSIGPIPE, 1);
        }

        // Re-validate after opening the wake FIFO (protects against racing QEMU shutdown/restart).
        let (generation, epoch, qemu_pid) = match format {
            RingFormat::Legacy => {
                // SAFETY: `base` is page-aligned and valid for `map_size` bytes.
                let hdr = unsafe { &*(base.as_ptr() as *const RingHeader) };
                if validate_header(hdr, map_size).is_err() {
                    unsafe { libc::munmap(base.as_ptr().cast(), map_size) };
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "input ring became invalid"));
                }
                hdr.writer_epoch.fetch_add(1, Ordering::Relaxed);
                (hdr.generation.load(Ordering::Relaxed), 0, hdr.qemu_pid.load(Ordering::Relaxed))
            }
            RingFormat::KosmBus => {
                // SAFETY: `base` is page-aligned and valid for `map_size` bytes.
                let hdr = unsafe { &*(base.as_ptr() as *const KosmRingHdr) };
                if validate_kosm_bus_header(hdr, map_size).is_err() {
                    unsafe { libc::munmap(base.as_ptr().cast(), map_size) };
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "kosm-bus input ring became invalid",
                    ));
                }
                hdr.prod_epoch.fetch_add(1, Ordering::Relaxed);
                (0, hdr.epoch.load(Ordering::Acquire), 0)
            }
        };

        Ok(Self {
            format,
            base,
            map_size,
            desc_offset,
            capacity,
            mask: capacity - 1,
            generation,
            epoch,
            qemu_pid,
            dev: st.st_dev as u64,
            ino: st.st_ino,
            ring_path: ring_path.to_path_buf(),
            ring_fd,
            wake_fd,
            seq: 1,
        })
    }

    /// True when attached to a Kosm-Bus Direct BAR 4 `kosm-input.shm` ring.
    pub fn is_kosm_bus(&self) -> bool {
        self.format == RingFormat::KosmBus
    }

    /// Returns `true` once the consumer is ready to receive events in the ring.
    ///
    /// For Kosm-Bus Direct BAR 4 (`kosm-input.shm`), the guest driver flips `irq_state` away
    /// from `KOSM_IRQ_ALWAYS` once it has probed; while it remains `KOSM_IRQ_ALWAYS`, writing
    /// to the ring would leave stale pre-OS events queued for replay after driver probe.
    /// Legacy QEMU `input.ring` has no `irq_state` gate and returns `true`.
    #[inline]
    pub fn guest_ready(&self) -> bool {
        match self.format {
            RingFormat::Legacy => true,
            RingFormat::KosmBus => {
                let hdr = self.kosm_header();
                hdr.magic.load(Ordering::Acquire) == KOSM_BUS_RING_MAGIC
                    && hdr.irq_state.load(Ordering::Acquire) != KOSM_IRQ_ALWAYS
            }
        }
    }

    #[inline]
    fn header(&self) -> &RingHeader {
        debug_assert_eq!(self.format, RingFormat::Legacy);
        // SAFETY: `self.base` is page-aligned and mapped for at least KOSM_INPUT_HEADER_SIZE bytes.
        unsafe { &*(self.base.as_ptr() as *const RingHeader) }
    }

    #[inline]
    fn kosm_header(&self) -> &KosmRingHdr {
        debug_assert_eq!(self.format, RingFormat::KosmBus);
        // SAFETY: `self.base` is page-aligned and mapped for at least 4096 bytes (>= 512 B).
        unsafe { &*(self.base.as_ptr() as *const KosmRingHdr) }
    }

    #[inline]
    fn entry_ptr(&self, idx: u32) -> *mut RingEvent {
        let slot = (idx & self.mask) as usize;
        // SAFETY: `slot < self.capacity`, and `self.map_size == self.desc_offset + capacity * 16`.
        unsafe { self.base.as_ptr().add(self.desc_offset).cast::<RingEvent>().add(slot) }
    }

    /// Live capability flags published by QEMU or the Kosm-Bus input service.
    pub fn capabilities(&self) -> u32 {
        match self.format {
            RingFormat::Legacy => self.header().flags.load(Ordering::Acquire),
            RingFormat::KosmBus => self.kosm_header().caps.load(Ordering::Acquire),
        }
    }

    /// True if QEMU advertises a relative mouse device alongside the tablet.
    pub fn has_mouse(&self) -> bool {
        (self.capabilities() & KOSM_INPUT_CAP_MOUSE) != 0
    }

    pub fn capacity(&self) -> u32 {
        self.capacity
    }

    pub fn events_consumed(&self) -> u64 {
        match self.format {
            RingFormat::Legacy => self.header().events_consumed.load(Ordering::Acquire),
            RingFormat::KosmBus => self.kosm_header().tail.load(Ordering::Acquire),
        }
    }

    pub fn batches_drained(&self) -> u64 {
        match self.format {
            RingFormat::Legacy => self.header().batches_drained.load(Ordering::Acquire),
            RingFormat::KosmBus => self.kosm_header().cons_batches.load(Ordering::Acquire),
        }
    }

    pub fn wakes_sent(&self) -> u64 {
        match self.format {
            RingFormat::Legacy => self.header().wakes_sent.load(Ordering::Relaxed),
            RingFormat::KosmBus => self.kosm_header().prod_kicks.load(Ordering::Relaxed),
        }
    }

    pub fn dropped_full(&self) -> u64 {
        match self.format {
            RingFormat::Legacy => self.header().dropped_full.load(Ordering::Relaxed),
            RingFormat::KosmBus => self.kosm_header().prod_full.load(Ordering::Relaxed),
        }
    }

    /// Checks whether the mapped ring still belongs to the same live QEMU instance.
    pub fn is_alive(&self) -> bool {
        match self.format {
            RingFormat::Legacy => {
                let hdr = self.header();
                if hdr.magic.load(Ordering::Acquire) != KOSM_INPUT_MAGIC
                    || hdr.generation.load(Ordering::Relaxed) != self.generation
                {
                    return false;
                }
                if self.qemu_pid > 0 {
                    let rc = unsafe { libc::kill(self.qemu_pid as libc::pid_t, 0) };
                    if rc != 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EPERM) {
                        return false;
                    }
                }
            }
            RingFormat::KosmBus => {
                let hdr = self.kosm_header();
                if hdr.magic.load(Ordering::Acquire) != KOSM_BUS_RING_MAGIC
                    || hdr.epoch.load(Ordering::Acquire) != self.epoch
                {
                    return false;
                }
            }
        }
        if let Ok(c_ring) = c_path(&self.ring_path) {
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::lstat(c_ring.as_ptr(), &mut st) } != 0
                || st.st_dev as u64 != self.dev
                || st.st_ino != self.ino
            {
                return false;
            }
        }
        true
    }

    /// Pushes a single event into the ring with Dekker / IRQ-coalescing wake suppression.
    pub fn push(&mut self, event: RingEvent) -> io::Result<bool> {
        Ok(self.push_batch(&[event])? == 1)
    }

    /// Pushes up to `events.len()` events in one atomic `head` advance and at most one wake byte,
    /// serialized across host processes via advisory `flock(LOCK_EX)` on the ring file descriptor.
    pub fn push_batch(&mut self, events: &[RingEvent]) -> io::Result<usize> {
        if events.is_empty() {
            return Ok(0);
        }
        let _flock = FlockGuard::lock_exclusive(self.ring_fd.as_raw_fd())?;
        match self.format {
            RingFormat::Legacy => self.push_batch_legacy(events),
            RingFormat::KosmBus => self.push_batch_kosm_bus(events),
        }
    }

    /// Like [`Self::push_batch`], but returns `Ok(None)` without acquiring `flock` or writing
    /// when a Kosm-Bus ring is not yet guest-ready (`!self.guest_ready()`). Re-checks readiness
    /// under `flock` to avoid racing with `InputService::reset()`.
    pub fn try_push_batch_if_ready(&mut self, events: &[RingEvent]) -> io::Result<Option<usize>> {
        if events.is_empty() {
            return Ok(Some(0));
        }
        if !self.guest_ready() {
            return Ok(None);
        }
        let _flock = FlockGuard::lock_exclusive(self.ring_fd.as_raw_fd())?;
        match self.format {
            RingFormat::Legacy => self.push_batch_legacy(events).map(Some),
            RingFormat::KosmBus => {
                if !self.guest_ready() {
                    return Ok(None);
                }
                self.push_batch_kosm_bus(events).map(Some)
            }
        }
    }

    /// Alias for [`Self::push_batch`].
    #[inline]
    pub fn push_events(&mut self, events: &[RingEvent]) -> io::Result<usize> {
        self.push_batch(events)
    }

    fn push_batch_legacy(&mut self, events: &[RingEvent]) -> io::Result<usize> {
        let hdr = self.header();
        if hdr.magic.load(Ordering::Acquire) != KOSM_INPUT_MAGIC {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "input ring closed by QEMU"));
        }

        let head = hdr.head.load(Ordering::Acquire);
        let tail = hdr.tail.load(Ordering::Acquire);
        let used = head.wrapping_sub(tail);
        if used > self.capacity {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "corrupt input ring indices"));
        }
        let free = (self.capacity - used) as usize;
        let to_write = events.len().min(free);
        if to_write < events.len() {
            hdr.dropped_full.fetch_add((events.len() - to_write) as u64, Ordering::Relaxed);
        }
        if to_write == 0 {
            // Even when full, wake the consumer if it is somehow parked.
            fence(Ordering::SeqCst);
            if hdr.reader_sleeping.compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                self.ring_doorbell()?;
            }
            return Ok(0);
        }

        let mut seq = self.seq;
        for (i, &orig) in events[..to_write].iter().enumerate() {
            let mut ev = orig;
            if ev.seq_or_ts == 0 {
                ev.seq_or_ts = seq;
                seq = seq.wrapping_add(1).max(1);
            }
            // SAFETY: slot is owned by producer because `used + i < capacity`.
            unsafe {
                std::ptr::write(self.entry_ptr(head.wrapping_add(i as u32)), ev);
            }
        }

        // Publish written entries, then Dekker SeqCst fence before checking reader_sleeping.
        // Atomically claim the 1 -> 0 sleep transition so burst events arriving before QEMU
        // wakes up do not issue redundant wake syscalls.
        hdr.head.store(head.wrapping_add(to_write as u32), Ordering::Release);
        fence(Ordering::SeqCst);
        let should_wake =
            hdr.reader_sleeping.compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire).is_ok();
        self.seq = seq;
        if should_wake {
            self.ring_doorbell()?;
        }
        Ok(to_write)
    }

    fn push_batch_kosm_bus(&mut self, events: &[RingEvent]) -> io::Result<usize> {
        let hdr = self.kosm_header();
        if hdr.magic.load(Ordering::Acquire) != KOSM_BUS_RING_MAGIC {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "kosm-bus input ring closed"));
        }

        let head = hdr.head.load(Ordering::Acquire);
        let tail = hdr.tail.load(Ordering::Acquire);
        let used = head.wrapping_sub(tail);
        if used > u64::from(self.capacity) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "corrupt kosm-bus input ring indices"));
        }
        let free = (u64::from(self.capacity) - used) as usize;
        let to_write = events.len().min(free);
        if to_write < events.len() {
            hdr.prod_full.fetch_add((events.len() - to_write) as u64, Ordering::Relaxed);
        }
        if to_write == 0 {
            fence(Ordering::SeqCst);
            self.maybe_wake_kosm_bus()?;
            return Ok(0);
        }

        let mut seq = self.seq;
        for (i, &orig) in events[..to_write].iter().enumerate() {
            let mut ev = orig;
            if ev.seq_or_ts == 0 {
                ev.seq_or_ts = seq;
                seq = seq.wrapping_add(1).max(1);
            }
            // SAFETY: slot is owned by producer because `used + i < capacity`.
            unsafe {
                std::ptr::write(self.entry_ptr((head.wrapping_add(i as u64)) as u32), ev);
            }
        }

        hdr.head.store(head.wrapping_add(to_write as u64), Ordering::Release);
        fence(Ordering::SeqCst);
        self.seq = seq;
        self.maybe_wake_kosm_bus()?;
        Ok(to_write)
    }

    fn maybe_wake_kosm_bus(&self) -> io::Result<()> {
        let hdr = self.kosm_header();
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
        if should_wake {
            self.ring_doorbell()?;
        }
        Ok(())
    }

    fn ring_doorbell(&self) -> io::Result<()> {
        let byte: u8 = 1;
        // SAFETY: valid 1-byte buffer and non-blocking wake_fd with F_SETNOSIGPIPE.
        let rc = unsafe { libc::write(self.wake_fd.as_raw_fd(), (&byte as *const u8).cast(), 1) };
        if rc == 1 {
            match self.format {
                RingFormat::Legacy => {
                    self.header().wakes_sent.fetch_add(1, Ordering::Relaxed);
                }
                RingFormat::KosmBus => {
                    self.kosm_header().prod_kicks.fetch_add(1, Ordering::Relaxed);
                }
            }
            return Ok(());
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            // EAGAIN means the FIFO already has unread wake bytes queued for QEMU.
            Some(libc::EAGAIN) | Some(libc::EINTR) => Ok(()),
            _ => Err(err),
        }
    }
}

impl Drop for InputRingWriter {
    fn drop(&mut self) {
        // SAFETY: `self.base` was returned by `mmap(..., self.map_size, ...)`.
        unsafe {
            libc::munmap(self.base.as_ptr().cast(), self.map_size);
        }
    }
}

#[cfg(test)]
mod flock_tests {
    use super::test_support::FakeKosmInputServer;
    use super::*;
    use std::thread;
    use std::time::{Duration, Instant};

    #[test]
    fn concurrent_writers_on_kosm_input_shm_serialize_under_flock() {
        let dir = tempfile::tempdir().unwrap();
        let shm_path = dir.path().join(KOSM_BUS_INPUT_SHM_FILE);
        let server = FakeKosmInputServer::create(
            shm_path.clone(),
            KOSM_BUS_INPUT_DEFAULT_CAPACITY,
            KOSM_INPUT_CAP_MOUSE | KOSM_INPUT_CAP_TABLET | KOSM_INPUT_CAP_KBD,
        )
        .unwrap();

        let w1 = InputRingWriter::open_with_wake(&shm_path, &wake_path_for_ring(&shm_path)).unwrap();
        let w2 = InputRingWriter::open_with_wake(&shm_path, &wake_path_for_ring(&shm_path)).unwrap();
        assert!(w1.is_kosm_bus() && w2.is_kosm_bus());

        const COUNT: i32 = 2_000;
        let consumer = thread::spawn(move || {
            let mut next = [1i32, 1i32];
            let mut got = 0usize;
            let deadline = Instant::now() + Duration::from_secs(10);
            while got < (COUNT as usize) * 2 && Instant::now() < deadline {
                let batch = server.drain();
                if batch.is_empty() {
                    thread::yield_now();
                    continue;
                }
                for ev in batch {
                    assert_eq!(ev.kind, KIND_REL_XY);
                    let id = ev.code as usize;
                    assert!(id < 2, "corrupt producer id {id}");
                    assert_eq!(ev.value, next[id], "corrupt/out-of-order value for writer {id}");
                    next[id] += 1;
                    got += 1;
                }
            }
            (got, next)
        });

        let spawn_writer = |mut w: InputRingWriter, id: i32| {
            thread::spawn(move || {
                let mut i = 1i32;
                while i <= COUNT {
                    let batch_len = (COUNT - i + 1).min(4) as usize;
                    let batch: Vec<RingEvent> =
                        (0..batch_len).map(|k| RingEvent::rel_xy(id, i + k as i32)).collect();
                    let pushed = w.push_events(&batch).unwrap();
                    if pushed == 0 {
                        thread::yield_now();
                    } else {
                        i += pushed as i32;
                    }
                }
            })
        };

        let h1 = spawn_writer(w1, 0);
        let h2 = spawn_writer(w2, 1);
        h1.join().unwrap();
        h2.join().unwrap();

        let (got, next) = consumer.join().unwrap();
        assert_eq!(got, (COUNT as usize) * 2);
        assert_eq!(next, [COUNT + 1, COUNT + 1]);
    }

    #[test]
    fn flock_guard_times_out_nonblocking_when_held_by_another_open_description() {
        let dir = tempfile::tempdir().unwrap();
        let shm_path = dir.path().join(KOSM_BUS_INPUT_SHM_FILE);
        let _server = FakeKosmInputServer::create(
            shm_path.clone(),
            KOSM_BUS_INPUT_DEFAULT_CAPACITY,
            KOSM_INPUT_CAP_MOUSE | KOSM_INPUT_CAP_TABLET | KOSM_INPUT_CAP_KBD,
        )
        .unwrap();

        // Hold LOCK_EX on a separate open file description to simulate a stalled peer.
        let holder = std::fs::OpenOptions::new().read(true).write(true).open(&shm_path).unwrap();
        // SAFETY: `holder` owns a valid open file descriptor.
        assert_eq!(unsafe { libc::flock(holder.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);

        let mut writer = InputRingWriter::open_with_wake(&shm_path, &wake_path_for_ring(&shm_path)).unwrap();
        let start = Instant::now();
        let err = writer.push(RingEvent::rel_xy(1, 2)).unwrap_err();
        let elapsed = start.elapsed();

        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert!(elapsed >= FLOCK_RETRY_TIMEOUT, "returned too early: {elapsed:?}");
        assert!(elapsed < Duration::from_millis(500), "blocked too long: {elapsed:?}");

        // Once the stalled peer releases the lock, writes succeed immediately again. It is unlocked and not
        // only closed: a process that another test is just starting has a copy of `holder` until its exec, and
        // that would keep the lock.
        // SAFETY: `holder` owns a valid open file descriptor.
        assert_eq!(unsafe { libc::flock(holder.as_raw_fd(), libc::LOCK_UN) }, 0);
        assert!(writer.push(RingEvent::rel_xy(3, 4)).unwrap());
    }
}
