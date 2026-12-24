// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A guest's driver on the card's PCI registers, for the tests of both hosts.

use std::time::{Duration, Instant};

use super::*;
use crate::gic::FakeIrqSink;
use crate::layout::{PCIE_MMIO64_BASE, RAM_BASE, host_page_size};
use crate::pci::bus::{PCI_COMMAND_MEMORY, PciBdf, PciBus};
use crate::pci::ecam::PciEcamDevice;
use crate::traits::{IrqChip, MmioDevice};
use crate::virtio::pci::VirtioPciDevice;
use crate::virtio::queue::{VRING_DESC_F_INDIRECT, VRING_DESC_F_NEXT};

pub(super) const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0xaa, 0xbb, 0xcc];
pub(super) const RAM: usize = 1 << 20;
pub(super) const RAM_END: u64 = RAM_BASE + RAM as u64;
pub(super) const SIZE: u16 = 8;
pub(super) const RINGS: [u64; 2] = [RAM_BASE, RAM_BASE + 0x4000];
pub(super) const AVAIL: u64 = 0x1000;
pub(super) const USED: u64 = 0x2000;
pub(super) const BUFFERS: u64 = RAM_BASE + 0x1_0000;
pub(super) const BUFFER: u64 = 0x1000;
pub(super) const PATIENCE: Duration = Duration::from_secs(5);

pub(super) const STATUS: u64 = 0x14;
pub(super) const CONFIG: u64 = 0x3000;
pub(super) const READY_FOR_FEATURES: u64 = 3;
pub(super) const FEATURES_OK: u64 = 11;
pub(super) const DRIVER_OK: u64 = 15;

pub(super) struct Guest {
    pub(super) card: Arc<HelperNetCard>,
    pub(super) mem: Arc<GuestMemory>,
    registers: Arc<dyn MmioDevice>,
    bar: u64,
}

impl Guest {
    pub(super) fn new(card: HelperNetCard) -> Self {
        Self::with_irq(card, Arc::new(FakeIrqSink::new()))
    }

    pub(super) fn with_irq(card: HelperNetCard, irq: Arc<dyn IrqChip>) -> Self {
        let card = Arc::new(card);
        card.start_worker().unwrap();

        let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, RAM.next_multiple_of(host_page_size())).unwrap());
        let bdf = PciBdf::new(0, 1, 0);
        let device = VirtioPciDevice::new(bdf, card.clone(), mem.clone(), irq);
        let bus = Arc::new(PciBus::new());
        bus.add_device(Arc::new(device)).unwrap();
        bus.ecam_device().write(PciEcamDevice::encode_offset(bdf, 0x04), 2, u64::from(PCI_COMMAND_MEMORY));
        let bar = bus.mapped_bar_ipa(bdf, 4).unwrap() - PCIE_MMIO64_BASE;
        let registers = bus.mmio64_device();
        Self { card, mem, registers, bar }
    }

    pub(super) fn write(&self, at: u64, size: usize, value: u64) {
        self.registers.write(self.bar + at, size, value);
    }

    /// Resets the card and brings a driver up on empty rings.
    pub(super) fn driver_up(&self) {
        self.write(STATUS, 1, 0);
        for ring in RINGS {
            self.mem.write_bytes(ring, &[0; 0x3000]).unwrap();
        }
        self.write(STATUS, 1, READY_FOR_FEATURES);
        self.write(0x08, 4, 1);
        self.write(0x0c, 4, 1);
        self.write(STATUS, 1, FEATURES_OK);
        for (queue, ring) in (0..).zip(RINGS) {
            self.write(0x16, 2, queue);
            self.write(0x18, 2, u64::from(SIZE));
            for (register, at) in [(0x20, ring), (0x28, ring + AVAIL), (0x30, ring + USED)] {
                self.write(register, 8, at);
            }
            self.write(0x1c, 2, 1);
        }
        self.write(STATUS, 1, DRIVER_OK);
    }

    pub(super) fn describe(&self, table: u64, at: u16, (addr, len, flags, next): (u64, u32, u16, u16)) {
        let mut raw = [0u8; 16];
        raw[0..8].copy_from_slice(&addr.to_le_bytes());
        raw[8..12].copy_from_slice(&len.to_le_bytes());
        raw[12..14].copy_from_slice(&flags.to_le_bytes());
        raw[14..16].copy_from_slice(&next.to_le_bytes());
        self.mem.write_bytes(table + 16 * u64::from(at), &raw).unwrap();
    }

    /// Makes the chain at `head` the ring's entry number `count`, and says so.
    pub(super) fn offer(&self, queue: u16, count: u16, head: u16) {
        let ring = RINGS[usize::from(queue)] + AVAIL;
        let slot = u64::from((count - 1) % SIZE);
        self.mem.write_bytes(ring + 4 + 2 * slot, &head.to_le_bytes()).unwrap();
        self.offer_index(queue, count);
    }

    pub(super) fn offer_index(&self, queue: u16, index: u16) {
        let ring = RINGS[usize::from(queue)] + AVAIL;
        self.mem.write_bytes(ring + 2, &index.to_le_bytes()).unwrap();
        self.write(0x1000 + 4 * u64::from(queue), 2, u64::from(queue));
    }

    /// Sends `frame` as the ring's entry number `count`.
    pub(super) fn send(&self, count: u16, frame: &[u8]) {
        let mut buffer = vec![0u8; VIRTIO_NET_HDR_LEN];
        buffer.extend_from_slice(frame);
        self.mem.write_bytes(BUFFERS, &buffer).unwrap();
        self.describe(RINGS[1], 0, (BUFFERS, buffer.len() as u32, 0, 0));
        self.offer(TX_QUEUE, count, 0);
    }

    pub(super) fn used(&self, queue: u16) -> u16 {
        let mut index = [0u8; 2];
        self.mem.read_bytes(RINGS[usize::from(queue)] + USED + 2, &mut index).unwrap();
        u16::from_le_bytes(index)
    }

    pub(super) fn wait_used(&self, queue: u16, count: u16) {
        let end = Instant::now() + PATIENCE;
        while self.used(queue) != count {
            assert!(Instant::now() < end, "queue {queue} is at {} and not {count}", self.used(queue));
            thread::sleep(Duration::from_millis(1));
        }
    }

    pub(super) fn used_len(&self, queue: u16, count: u16) -> u32 {
        let slot = u64::from((count - 1) % SIZE);
        self.mem.read_u32_le(RINGS[usize::from(queue)] + USED + 4 + 8 * slot + 4).unwrap()
    }

    pub(super) fn link(&self) -> u64 {
        self.registers.read(self.bar + CONFIG + 6, 2)
    }

    /// Clock ticks of a millisecond that the card's thread has run, as the kernel counts them.
    #[cfg(target_os = "linux")]
    pub(super) fn thread_time(&self) -> u64 {
        let thread = self.card.thread.lock().unwrap();
        let id = std::os::unix::thread::JoinHandleExt::as_pthread_t(thread.as_ref().unwrap());
        let mut clock = 0;
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: the thread runs for as long as its handle is held here, and both outputs are the test's own.
        unsafe {
            assert_eq!(libc::pthread_getcpuclockid(id, &mut clock), 0);
            assert_eq!(libc::clock_gettime(clock, &mut time), 0);
        }
        time.tv_sec as u64 * 1000 + time.tv_nsec as u64 / 1_000_000
    }

    /// Milliseconds that the card's thread has run.
    #[cfg(windows)]
    pub(super) fn thread_time(&self) -> u64 {
        thread_time(self.card.thread.lock().unwrap().as_ref().unwrap())
    }
}

/// Milliseconds that a thread has run, which Windows counts in steps of 16.
#[cfg(windows)]
pub(crate) fn thread_time(thread: &JoinHandle<()>) -> u64 {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetThreadTimes;

    let mut times = [FILETIME::default(); 4];
    let [created, ended, kernel, user] = &mut times;
    // SAFETY: the thread's handle is held here, and the four outputs are the test's own.
    assert_ne!(unsafe { GetThreadTimes(thread.as_raw_handle().cast(), created, ended, kernel, user) }, 0);
    let units: u64 = [times[2], times[3]].iter().map(|time| u64::from(time.dwLowDateTime)).sum();
    units / 10_000
}

type Breaks = fn(&Guest, u64);

/// What a guest can do to its send queue, with a free page for it to use, so that the ring contradicts itself.
pub(super) const WAYS_TO_BREAK_A_RING: [(&str, Breaks); 7] = [
    ("a head outside the table", |guest, _| guest.offer(TX_QUEUE, 1, SIZE)),
    ("more entries than the ring has", |guest, _| guest.offer_index(TX_QUEUE, SIZE + 1)),
    ("a chain that never ends", |guest, _| {
        guest.describe(RINGS[1], 0, (BUFFERS, 64, VRING_DESC_F_NEXT, 0));
        guest.offer(TX_QUEUE, 1, 0);
    }),
    ("a next outside the table", |guest, _| {
        guest.describe(RINGS[1], 0, (BUFFERS, 64, VRING_DESC_F_NEXT, u16::MAX));
        guest.offer(TX_QUEUE, 1, 0);
    }),
    ("an indirect table that never ends", |guest, table| {
        guest.describe(table, 0, (BUFFERS, 0, VRING_DESC_F_NEXT, 0));
        guest.describe(RINGS[1], 0, (table, !15, VRING_DESC_F_INDIRECT, 0));
        guest.offer(TX_QUEUE, 1, 0);
    }),
    ("an indirect table outside memory", |guest, _| {
        guest.describe(RINGS[1], 0, (RAM_END, 32, VRING_DESC_F_INDIRECT, 0));
        guest.offer(TX_QUEUE, 1, 0);
    }),
    ("an indirect table in an indirect table", |guest, table| {
        guest.describe(table, 0, (table, 16, VRING_DESC_F_INDIRECT, 0));
        guest.describe(RINGS[1], 0, (table, 16, VRING_DESC_F_INDIRECT, 0));
        guest.offer(TX_QUEUE, 1, 0);
    }),
];
