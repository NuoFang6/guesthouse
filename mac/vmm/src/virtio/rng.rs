// SPDX-License-Identifier: GPL-2.0-or-later
//! Modern VirtIO 1.0 Entropy device (`virtio-rng-pci`, `1af4:1044`) backed by `libc::getentropy`.

use std::sync::{Arc, Mutex};

use crate::mem::GuestMemory;
use crate::virtio::VIRTIO_COMMON_FEATURES;
use crate::virtio::pci::{VirtioActivateContext, VirtioDevice, VirtioInterrupt};
use crate::virtio::queue::Virtqueue;

const VIRTIO_ID_RNG: u16 = 4;
const PCI_CLASS_MISC: u32 = 0x00_ff_00;
const RNG_QUEUE_SIZE: u16 = 64;
const GETENTROPY_MAX_CHUNK: usize = 256;

struct RngActive {
    queue: Virtqueue,
    mem: Arc<GuestMemory>,
    interrupt: Arc<VirtioInterrupt>,
}

/// VirtIO 1.0 RNG device filling guest buffers from host CSPRNG (`getentropy`).
pub struct VirtioRngDevice {
    active: Mutex<Option<RngActive>>,
}

impl Default for VirtioRngDevice {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtioRngDevice {
    pub fn new() -> Self {
        Self { active: Mutex::new(None) }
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
        if let Some(queue) = ctx.queues.into_iter().next() {
            *self.active.lock().unwrap() =
                Some(RngActive { queue, mem: ctx.mem, interrupt: ctx.interrupt });
        }
    }

    fn notify_queue(&self, queue_idx: u16) {
        if queue_idx != 0 {
            return;
        }
        let mut guard = self.active.lock().unwrap();
        let Some(st) = guard.as_mut() else {
            return;
        };
        let old_used = st.queue.next_used;
        let mut processed = 0u32;
        let mut chunk = [0u8; GETENTROPY_MAX_CHUNK];

        while let Some(chain) = st.queue.pop_avail(&st.mem) {
            let mut total_written = 0u32;
            for d in &chain.descs {
                if !d.write || d.len == 0 {
                    continue;
                }
                let mut offset = 0usize;
                let len = d.len as usize;
                while offset < len {
                    let n = (len - offset).min(GETENTROPY_MAX_CHUNK);
                    // SAFETY: `chunk` is a valid writable stack buffer with `n <= 256`.
                    let rc = unsafe { libc::getentropy(chunk.as_mut_ptr().cast(), n) };
                    if rc != 0 {
                        break;
                    }
                    if st.mem.write_bytes(d.addr + offset as u64, &chunk[..n]).is_none() {
                        break;
                    }
                    offset += n;
                    total_written = total_written.saturating_add(n as u32);
                }
            }
            st.queue.push_used_no_notify(&st.mem, chain.head, total_written);
            processed += 1;
        }

        if processed > 0 && st.queue.should_notify_since(&st.mem, old_used) {
            st.interrupt.notify_queue(0);
        }
    }

    fn reset(&self) {
        *self.active.lock().unwrap() = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gic::FakeIrqSink;
    use crate::layout::{HOST_PAGE_SIZE, RAM_BASE};
    use crate::pci::bus::{PCI_COMMAND_MEMORY, PciBdf, PciBus};
    use crate::pci::ecam::PciEcamDevice;
    use crate::virtio::pci::VirtioPciDevice;
    use crate::virtio::queue::VRING_DESC_F_WRITE;

    #[test]
    fn virtio_rng_fills_large_guest_buffer_in_256_byte_chunks() {
        let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, 4 * HOST_PAGE_SIZE).unwrap());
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

        // Request 600 bytes (spans 3 getentropy calls: 256 + 256 + 88).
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
}
