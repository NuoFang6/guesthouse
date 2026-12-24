// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Modern VirtIO 1.0 Entropy device (`virtio-rng-pci`, `1af4:1044`) backed by the host CSPRNG.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::mem::GuestMemory;
use crate::virtio::VIRTIO_COMMON_FEATURES;
use crate::virtio::pci::{VirtioActivateContext, VirtioDevice, VirtioInterrupt};
use crate::virtio::queue::Virtqueue;

const VIRTIO_ID_RNG: u16 = 4;
const PCI_CLASS_MISC: u32 = 0x00_ff_00;
const RNG_QUEUE_SIZE: u16 = 64;
const GETENTROPY_MAX_CHUNK: usize = 256;
/// Upper bound on entropy bytes filled per VirtIO RNG request (keeps synchronous vCPU exit < 1 ms).
const MAX_RNG_BYTES_PER_REQ: usize = 4096;

struct RngActive {
    queue: Virtqueue,
    mem: Arc<GuestMemory>,
    interrupt: Arc<VirtioInterrupt>,
}

/// VirtIO 1.0 RNG device filling guest buffers from the host CSPRNG.
pub struct VirtioRngDevice {
    stopping: AtomicBool,
    active: Mutex<Option<RngActive>>,
}

impl Default for VirtioRngDevice {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtioRngDevice {
    pub fn new() -> Self {
        Self { stopping: AtomicBool::new(false), active: Mutex::new(None) }
    }
}

impl VirtioDevice for VirtioRngDevice {
    fn device_id(&self) -> u16 {
        VIRTIO_ID_RNG
    }

    fn pci_class(&self) -> u32 {
        PCI_CLASS_MISC
    }

    fn device_features(&self) -> u64 {
        VIRTIO_COMMON_FEATURES
    }

    fn num_queues(&self) -> u16 {
        1
    }

    fn queue_max_size(&self, _q: u16) -> u16 {
        RNG_QUEUE_SIZE
    }

    fn read_config(&self, _offset: u64, data: &mut [u8]) {
        data.fill(0);
    }

    fn activate(&self, ctx: VirtioActivateContext) {
        self.stopping.store(false, Ordering::Release);
        if let Some(queue) = ctx.queues.into_iter().next() {
            *self.active.lock().unwrap() = Some(RngActive { queue, mem: ctx.mem, interrupt: ctx.interrupt });
        }
    }

    fn notify_queue(&self, queue_idx: u16) {
        if queue_idx != 0 || self.stopping.load(Ordering::Acquire) {
            return;
        }
        let mut guard = self.active.lock().unwrap();
        let Some(st) = guard.as_mut() else {
            return;
        };
        let max_batch = st.queue.max_batch_size();
        let mut chunk = [0u8; GETENTROPY_MAX_CHUNK];

        // The guest tells us of the next request only once it was asked to. One that came before that is seen here.
        while st.queue.has_avail(&st.mem) && !self.stopping.load(Ordering::Acquire) {
            let old_used = st.queue.next_used;
            let processed = st.queue.drain_avail_bounded(
                &st.mem,
                max_batch,
                || self.stopping.load(Ordering::Acquire),
                |q, chain| {
                    let mut total_written = 0usize;
                    'descs: for d in &chain.descs {
                        if total_written >= MAX_RNG_BYTES_PER_REQ {
                            break;
                        }
                        if !d.write || d.len == 0 {
                            continue;
                        }
                        let rem = MAX_RNG_BYTES_PER_REQ - total_written;
                        let target = (d.len as usize).min(rem);
                        let mut offset = 0usize;
                        while offset < target {
                            let n = (target - offset).min(GETENTROPY_MAX_CHUNK);
                            let Some(gpa) = d.addr.checked_add(offset as u64) else {
                                break;
                            };
                            if crate::os::get_random_bytes(&mut chunk[..n]).is_err() {
                                break 'descs;
                            }
                            if st.mem.write_bytes(gpa, &chunk[..n]).is_none() {
                                break;
                            }
                            offset += n;
                            total_written += n;
                        }
                    }
                    q.push_used_no_notify(&st.mem, chain.head, total_written as u32);
                },
            );

            if processed > 0 && st.queue.should_notify_since(&st.mem, old_used) {
                st.interrupt.notify_queue(0);
            }
            st.queue.arm_notification(&st.mem);
        }
    }

    fn reset(&self) {
        self.stopping.store(true, Ordering::Release);
        *self.active.lock().unwrap() = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gic::FakeIrqSink;
    use crate::layout::{
        GICM_DOORBELL_IPA, MSI_INTID_BASE, PCIE_MMIO32_BASE, PCIE_MMIO64_BASE, RAM_BASE, host_page_size,
    };
    use crate::pci::bus::{PCI_COMMAND_MEMORY, PciBdf, PciBus};
    use crate::pci::ecam::PciEcamDevice;
    use crate::virtio::VIRTIO_RING_F_EVENT_IDX;
    use crate::virtio::pci::VirtioPciDevice;
    use crate::virtio::queue::{VRING_DESC_F_NEXT, VRING_DESC_F_WRITE, read_u16_le, write_u16_le};
    use std::hint::spin_loop;
    use std::sync::atomic::fence;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    #[test]
    fn virtio_rng_fills_large_guest_buffer_in_256_byte_chunks() {
        let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, 6 * host_page_size()).unwrap());
        let irq = Arc::new(FakeIrqSink::new());
        let rng = Arc::new(VirtioRngDevice::new());
        let bdf = PciBdf::new(0, 4, 0);
        let dev = Arc::new(VirtioPciDevice::new(bdf, rng, mem.clone(), irq));
        let bus = Arc::new(PciBus::new());
        bus.add_device(dev).unwrap();

        let ecam = bus.ecam_device();
        let mmio64 = bus.mmio64_device();
        ecam.write(PciEcamDevice::encode_offset(bdf, 0x04), 2, u64::from(PCI_COMMAND_MEMORY));
        let rel = bus.mapped_bar_ipa(bdf, 4).unwrap() - crate::layout::PCIE_MMIO64_BASE;

        mmio64.write(rel + 0x14, 1, 0x03);
        mmio64.write(rel + 0x08, 4, 1);
        mmio64.write(rel + 0x0c, 4, 1); // VIRTIO_F_VERSION_1
        mmio64.write(rel + 0x14, 1, 0x0b);

        let desc = RAM_BASE;
        let avail = RAM_BASE + 0x1000;
        let used = RAM_BASE + 0x2000;
        let out = RAM_BASE + 0x3000;
        mmio64.write(rel + 0x16, 2, 0);
        mmio64.write(rel + 0x18, 2, 16);
        mmio64.write(rel + 0x20, 8, desc);
        mmio64.write(rel + 0x28, 8, avail);
        mmio64.write(rel + 0x30, 8, used);
        mmio64.write(rel + 0x1c, 2, 1);
        mmio64.write(rel + 0x14, 1, 0x0f);

        // Request 600 bytes (spans 3 random fills: 256 + 256 + 88).
        let mut raw = [0u8; 16];
        raw[0..8].copy_from_slice(&out.to_le_bytes());
        raw[8..12].copy_from_slice(&600u32.to_le_bytes());
        raw[12..14].copy_from_slice(&VRING_DESC_F_WRITE.to_le_bytes());
        mem.write_bytes(desc, &raw).unwrap();
        mem.write_bytes(avail + 4, &0u16.to_le_bytes()).unwrap();
        mem.write_bytes(avail + 2, &1u16.to_le_bytes()).unwrap();

        mmio64.write(rel + 0x1000, 2, 0);

        assert_eq!(mem.read_u32_le(used + 8), Some(600));
        let mut entropy = vec![0u8; 600];
        mem.read_bytes(out, &mut entropy).unwrap();
        assert!(entropy.iter().any(|&b| b != 0));
    }

    /// The device as a driver with MSI-X sets it up, with a queue of 16 whose descriptors are at the start of the
    /// memory. What comes back with its interrupts tells it of new requests, and returns once it has done its work.
    fn started(mem: &Arc<GuestMemory>, avail: u64, used: u64) -> (Arc<FakeIrqSink>, impl Fn()) {
        let bdf = PciBdf::new(0, 5, 0);
        let irq = Arc::new(FakeIrqSink::new());
        let bus = Arc::new(PciBus::new());
        let rng = Arc::new(VirtioRngDevice::new());
        bus.add_device(Arc::new(VirtioPciDevice::new(bdf, rng, mem.clone(), irq.clone()))).unwrap();
        let (ecam, mmio32, mmio64) = (bus.ecam_device(), bus.mmio32_device(), bus.mmio64_device());
        ecam.write(PciEcamDevice::encode_offset(bdf, 0x04), 2, u64::from(PCI_COMMAND_MEMORY));

        let table = bus.mapped_bar_ipa(bdf, 0).unwrap() - PCIE_MMIO32_BASE;
        mmio32.write(table, 8, GICM_DOORBELL_IPA);
        mmio32.write(table + 8, 4, u64::from(MSI_INTID_BASE));
        mmio32.write(table + 12, 4, 0);
        ecam.write(PciEcamDevice::encode_offset(bdf, 0x42), 2, 1 << 15);

        let rel = bus.mapped_bar_ipa(bdf, 4).unwrap() - PCIE_MMIO64_BASE;
        for (at, size, value) in [
            (0x14, 1, 0x03),
            (0x08, 4, 1),
            (0x0c, 4, 1), // VIRTIO_F_VERSION_1
            (0x14, 1, 0x0b),
            (0x16, 2, 0),
            (0x18, 2, 16),
            (0x1a, 2, 0),
            (0x20, 8, RAM_BASE),
            (0x28, 8, avail),
            (0x30, 8, used),
            (0x1c, 2, 1),
            (0x14, 1, 0x0f),
        ] {
            mmio64.write(rel + at, size, value);
        }
        (irq, move || mmio64.write(rel + 0x1000, 2, 0))
    }

    /// A buffer of a request. If `more`, the next descriptor is part of the request too.
    fn buffer(mem: &GuestMemory, index: u16, at: u64, len: u32, more: bool) {
        let flags = VRING_DESC_F_WRITE | if more { VRING_DESC_F_NEXT } else { 0 };
        let mut raw = [0u8; 16];
        raw[0..8].copy_from_slice(&at.to_le_bytes());
        raw[8..12].copy_from_slice(&len.to_le_bytes());
        raw[12..14].copy_from_slice(&flags.to_le_bytes());
        raw[14..16].copy_from_slice(&(index + 1).to_le_bytes());
        mem.write_bytes(RAM_BASE + 16 * u64::from(index), &raw).unwrap();
    }

    /// The guest's processor stands still while the device works, so how much it does for one request has an end.
    #[test]
    fn a_request_gets_4096_bytes_however_much_it_asks_for() {
        const AVAIL: u64 = RAM_BASE + 0x1000;
        const USED: u64 = RAM_BASE + 0x2000;
        const SECOND: u64 = RAM_BASE + 0x3000;
        const FIRST: u64 = RAM_BASE + 0x4000;
        const KEPT: [u8; 64] = [0x5a; 64];

        let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, 6 * host_page_size()).unwrap());
        let (_irq, notify) = started(&mem, AVAIL, USED);
        // Twice 4 GiB, less one byte.
        buffer(&mem, 0, FIRST, u32::MAX, true);
        buffer(&mem, 1, SECOND, u32::MAX, false);
        // What comes after the first 4096 bytes, and the second buffer.
        let beyond = [FIRST + 4096, SECOND];
        beyond.iter().for_each(|at| mem.write_bytes(*at, &KEPT).unwrap());
        write_u16_le(&mem, AVAIL + 2, 1).unwrap();
        notify();

        assert_eq!(read_u16_le(&mem, USED + 2), Some(1));
        assert_eq!(mem.read_u32_le(USED + 8), Some(4096));
        for at in beyond {
            let mut now = [0u8; 64];
            mem.read_bytes(at, &mut now).unwrap();
            assert_eq!(now, KEPT, "at {at:#x}");
        }
    }

    /// Other processors of the guest may offer more requests all the time. It still hears of the finished ones after
    /// as many as the queue has room for.
    #[test]
    fn the_guest_hears_of_a_full_queue_before_the_device_goes_on() {
        const USED: u64 = RAM_BASE + 0x2000;
        // The device notes at the end of the used ring how many bytes the 16th request got. The number of requests
        // offered so far is at the same place. So as soon as that one is done, there are 32.
        const AVAIL: u64 = USED + 4 + 8 * 15 + 4 - 2;

        let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, 6 * host_page_size()).unwrap());
        let (irq, notify) = started(&mem, AVAIL, USED);
        // Each entry of the ring offers this one.
        buffer(&mem, 0, RAM_BASE + 0x3000, 32, false);
        write_u16_le(&mem, AVAIL + 2, 16).unwrap();
        notify();

        assert_eq!(read_u16_le(&mem, USED + 2), Some(32), "requests done");
        assert_eq!(irq.take_events().len(), 2, "interrupts");
    }

    /// A driver with `VIRTIO_RING_F_EVENT_IDX`, as Linux' is, notifies the device only when that has asked for it.
    /// This one does so on another processor, and goes on with the next request meanwhile.
    #[test]
    fn no_request_is_lost_whenever_it_comes() {
        const QUEUE: u16 = 16;
        const REQUESTS: u16 = 20_000;
        const DESC: u64 = RAM_BASE;
        const AVAIL: u64 = RAM_BASE + 0x1000;
        const USED: u64 = RAM_BASE + 0x2000;

        let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, 6 * host_page_size()).unwrap());
        let bdf = PciBdf::new(0, 6, 0);
        let rng = Arc::new(VirtioRngDevice::new());
        let bus = Arc::new(PciBus::new());
        let irq = Arc::new(FakeIrqSink::new());
        bus.add_device(Arc::new(VirtioPciDevice::new(bdf, rng, mem.clone(), irq))).unwrap();
        let command = PciEcamDevice::encode_offset(bdf, 0x04);
        bus.ecam_device().write(command, 2, u64::from(PCI_COMMAND_MEMORY));
        let mmio64 = bus.mmio64_device();
        let rel = bus.mapped_bar_ipa(bdf, 4).unwrap() - crate::layout::PCIE_MMIO64_BASE;
        for (at, size, value) in [
            (0x14, 1, 0x03),
            (0x08, 4, 0),
            (0x0c, 4, VIRTIO_RING_F_EVENT_IDX),
            (0x08, 4, 1),
            (0x0c, 4, 1), // VIRTIO_F_VERSION_1
            (0x14, 1, 0x0b),
            (0x16, 2, 0),
            (0x18, 2, QUEUE.into()),
            (0x20, 8, DESC),
            (0x28, 8, AVAIL),
            (0x30, 8, USED),
            (0x1c, 2, 1),
            (0x14, 1, 0x0f),
        ] {
            mmio64.write(rel + at, size, value);
        }
        let mut raw = [0u8; 16];
        raw[0..8].copy_from_slice(&(RAM_BASE + 0x3000).to_le_bytes());
        raw[8..12].copy_from_slice(&64u32.to_le_bytes());
        raw[12..14].copy_from_slice(&VRING_DESC_F_WRITE.to_le_bytes());
        // Each entry of the ring offers this one descriptor.
        mem.write_bytes(DESC, &raw).unwrap();

        let index = |at| read_u16_le(&mem, at).unwrap();
        let wait_for = |count: u16| {
            let end = Instant::now() + Duration::from_secs(10);
            while index(USED + 2) < count {
                assert!(Instant::now() < end, "only {} of {count} requests were answered", index(USED + 2));
                spin_loop();
            }
        };
        let (notify, notified) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| notified.into_iter().for_each(|()| mmio64.write(rel + 0x1000, 2, 0)));
            // Goes with this closure, also with a check that fails, and the other thread with it.
            let notify = notify;
            for given in 0..REQUESTS {
                // At first only one at a time, and later as many as there is room for.
                wait_for(if given < 100 { given } else { given.saturating_sub(QUEUE - 1) });
                write_u16_le(&mem, AVAIL + 2, given + 1).unwrap();
                fence(Ordering::SeqCst);
                if index(USED + 4 + 8 * u64::from(QUEUE)) == given {
                    notify.send(()).unwrap();
                }
            }
            wait_for(REQUESTS);
        });
    }
}
