// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Stand-in legacy QEMU and Kosm-Bus BAR 4 input ring consumers for unit and integration tests.

use super::*;

/// Stand-in QEMU consumer for unit and integration tests.
pub struct FakeRingServer {
    base: NonNull<u8>,
    map_size: usize,
    capacity: u32,
    mask: u32,
    wake_fd: OwnedFd,
    pub ring_path: PathBuf,
    pub wake_path: PathBuf,
}

unsafe impl Send for FakeRingServer {}

impl FakeRingServer {
    pub fn create(ring_path: PathBuf, capacity: u32, caps: u32) -> io::Result<Self> {
        assert!(capacity_valid(capacity));
        let wake_path = wake_path_for_ring(&ring_path);
        let map_size = ring_bytes(capacity);
        let _ = std::fs::remove_file(&ring_path);
        let _ = std::fs::remove_file(&wake_path);

        let c_ring = c_path(&ring_path)?;
        let raw_fd = unsafe {
            libc::open(c_ring.as_ptr(), libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC, 0o600)
        };
        if raw_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let ring_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        if unsafe { libc::ftruncate(ring_fd.as_raw_fd(), map_size as libc::off_t) } < 0 {
            return Err(io::Error::last_os_error());
        }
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
        let base = NonNull::new(mapped.cast::<u8>()).unwrap();
        unsafe { std::ptr::write_bytes(base.as_ptr(), 0, map_size) };

        let hdr = unsafe { &*(base.as_ptr() as *const RingHeader) };
        hdr.version.store(KOSM_INPUT_VERSION, Ordering::Relaxed);
        hdr.capacity.store(capacity, Ordering::Relaxed);
        hdr.entry_size.store(KOSM_INPUT_ENTRY_SIZE as u32, Ordering::Relaxed);
        hdr.flags.store(caps, Ordering::Relaxed);
        hdr.qemu_pid.store(std::process::id(), Ordering::Relaxed);
        hdr.generation.store(0x1234_5678_9ABC_DEF0, Ordering::Relaxed);
        hdr.reader_sleeping.store(1, Ordering::Relaxed);

        let c_wake = c_path(&wake_path)?;
        if unsafe { libc::mkfifo(c_wake.as_ptr(), 0o600) } < 0 {
            unsafe { libc::munmap(base.as_ptr().cast(), map_size) };
            return Err(io::Error::last_os_error());
        }
        let raw_wake =
            unsafe { libc::open(c_wake.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if raw_wake < 0 {
            let err = io::Error::last_os_error();
            unsafe { libc::munmap(base.as_ptr().cast(), map_size) };
            return Err(err);
        }
        let wake_fd = unsafe { OwnedFd::from_raw_fd(raw_wake) };

        hdr.magic.store(KOSM_INPUT_MAGIC, Ordering::Release);
        Ok(Self { base, map_size, capacity, mask: capacity - 1, wake_fd, ring_path, wake_path })
    }

    pub fn header(&self) -> &RingHeader {
        unsafe { &*(self.base.as_ptr() as *const RingHeader) }
    }

    /// Waits up to `timeout_ms` on the wake FIFO and drains all available events with Dekker protocol.
    pub fn drain(&self, timeout_ms: i32) -> Vec<RingEvent> {
        let hdr = self.header();
        let mut out = Vec::new();
        let mut pfd = libc::pollfd { fd: self.wake_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        if hdr.head.load(Ordering::Acquire) == hdr.tail.load(Ordering::Relaxed) && timeout_ms != 0 {
            unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        }
        let mut sink = [0u8; 64];
        while unsafe { libc::read(self.wake_fd.as_raw_fd(), sink.as_mut_ptr().cast(), sink.len()) } > 0 {}

        loop {
            hdr.reader_sleeping.store(0, Ordering::Release);
            let mut tail = hdr.tail.load(Ordering::Acquire);
            let head = hdr.head.load(Ordering::Acquire);
            let avail = head.wrapping_sub(tail);
            if avail > 0 && avail <= self.capacity {
                for i in 0..avail {
                    let slot = ((tail.wrapping_add(i)) & self.mask) as usize;
                    let ev = unsafe {
                        std::ptr::read(
                            self.base.as_ptr().add(KOSM_INPUT_HEADER_SIZE).cast::<RingEvent>().add(slot),
                        )
                    };
                    out.push(ev);
                }
                tail = tail.wrapping_add(avail);
                hdr.tail.store(tail, Ordering::Release);
                hdr.events_consumed.fetch_add(avail as u64, Ordering::Relaxed);
                hdr.batches_drained.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            hdr.reader_sleeping.store(1, Ordering::Relaxed);
            fence(Ordering::SeqCst);
            if hdr.head.load(Ordering::Acquire) == tail {
                break;
            }
        }
        out
    }
}

impl Drop for FakeRingServer {
    fn drop(&mut self) {
        self.header().magic.store(0, Ordering::Release);
        unsafe { libc::munmap(self.base.as_ptr().cast(), self.map_size) };
        let _ = std::fs::remove_file(&self.wake_path);
        let _ = std::fs::remove_file(&self.ring_path);
    }
}

/// Stand-in Kosm-Bus BAR 4 (`kosm-input.shm` + `kosm-input.wake`) guest consumer for tests.
pub struct FakeKosmInputServer {
    base: NonNull<u8>,
    map_size: usize,
    capacity: u32,
    mask: u32,
    wake_fd: OwnedFd,
    pub shm_path: PathBuf,
    pub wake_path: PathBuf,
}

unsafe impl Send for FakeKosmInputServer {}

impl FakeKosmInputServer {
    pub fn create(shm_path: PathBuf, capacity: u32, caps: u32) -> io::Result<Self> {
        assert!(capacity_valid(capacity));
        let wake_path = wake_path_for_ring(&shm_path);
        let map_size =
            (KOSM_BUS_INPUT_DESC_OFFSET + (capacity as usize) * KOSM_INPUT_ENTRY_SIZE).max(64 * 1024);
        let _ = std::fs::remove_file(&shm_path);
        let _ = std::fs::remove_file(&wake_path);

        let c_shm = c_path(&shm_path)?;
        let raw_fd = unsafe {
            libc::open(c_shm.as_ptr(), libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC, 0o600)
        };
        if raw_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let shm_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        if unsafe { libc::ftruncate(shm_fd.as_raw_fd(), map_size as libc::off_t) } < 0 {
            return Err(io::Error::last_os_error());
        }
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
            return Err(io::Error::last_os_error());
        }
        let base = NonNull::new(mapped.cast::<u8>()).unwrap();
        unsafe { std::ptr::write_bytes(base.as_ptr(), 0, map_size) };

        let hdr = unsafe { &*(base.as_ptr() as *const KosmRingHdr) };
        hdr.version.store(KOSM_BUS_RING_VERSION, Ordering::Relaxed);
        hdr.service_id.store(KOSM_BUS_SVC_INPUT, Ordering::Relaxed);
        hdr.capacity.store(capacity, Ordering::Relaxed);
        hdr.entry_size.store(KOSM_INPUT_ENTRY_SIZE as u32, Ordering::Relaxed);
        hdr.desc_offset.store(KOSM_BUS_INPUT_DESC_OFFSET as u32, Ordering::Relaxed);
        hdr.region_size.store(map_size as u64, Ordering::Relaxed);
        hdr.irq_state.store(KOSM_IRQ_ARMED, Ordering::Relaxed);
        hdr.caps.store(caps, Ordering::Relaxed);

        let c_wake = c_path(&wake_path)?;
        if unsafe { libc::mkfifo(c_wake.as_ptr(), 0o600) } < 0 {
            unsafe { libc::munmap(base.as_ptr().cast(), map_size) };
            return Err(io::Error::last_os_error());
        }
        let raw_wake =
            unsafe { libc::open(c_wake.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if raw_wake < 0 {
            let err = io::Error::last_os_error();
            unsafe { libc::munmap(base.as_ptr().cast(), map_size) };
            return Err(err);
        }
        let wake_fd = unsafe { OwnedFd::from_raw_fd(raw_wake) };

        hdr.magic.store(KOSM_BUS_RING_MAGIC, Ordering::Release);
        Ok(Self { base, map_size, capacity, mask: capacity - 1, wake_fd, shm_path, wake_path })
    }

    pub fn header(&self) -> &KosmRingHdr {
        unsafe { &*(self.base.as_ptr() as *const KosmRingHdr) }
    }

    pub fn read_wake_bytes(&self) -> usize {
        let mut total = 0usize;
        let mut buf = [0u8; 64];
        loop {
            let n = unsafe { libc::read(self.wake_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                total += n as usize;
            } else {
                break;
            }
        }
        total
    }

    pub fn read_event_at(&self, slot: usize) -> RingEvent {
        assert!(slot < self.capacity as usize);
        unsafe {
            std::ptr::read(self.base.as_ptr().add(KOSM_BUS_INPUT_DESC_OFFSET).cast::<RingEvent>().add(slot))
        }
    }

    pub fn drain(&self) -> Vec<RingEvent> {
        let hdr = self.header();
        let mut out = Vec::new();
        let mut tail = hdr.tail.load(Ordering::Acquire);
        let head = hdr.head.load(Ordering::Acquire);
        let avail = head.wrapping_sub(tail);
        if avail > 0 && avail <= u64::from(self.capacity) {
            for i in 0..avail {
                let slot = ((tail.wrapping_add(i)) as u32 & self.mask) as usize;
                out.push(self.read_event_at(slot));
            }
            tail = tail.wrapping_add(avail);
            hdr.tail.store(tail, Ordering::Release);
            hdr.cons_batches.fetch_add(1, Ordering::Relaxed);
        }
        out
    }
}

impl Drop for FakeKosmInputServer {
    fn drop(&mut self) {
        self.header().magic.store(0, Ordering::Release);
        unsafe { libc::munmap(self.base.as_ptr().cast(), self.map_size) };
        let _ = std::fs::remove_file(&self.wake_path);
        let _ = std::fs::remove_file(&self.shm_path);
    }
}
