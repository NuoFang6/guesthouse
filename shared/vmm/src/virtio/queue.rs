// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! VirtIO 1.0 split virtqueue with chained descriptors, `VRING_DESC_F_INDIRECT`,
//! `VIRTIO_RING_F_EVENT_IDX`, and `VRING_AVAIL_F_NO_INTERRUPT` support.

use std::sync::atomic::{Ordering, fence};

use crate::mem::GuestMemory;

pub const VRING_DESC_F_NEXT: u16 = 1 << 0;
pub const VRING_DESC_F_WRITE: u16 = 1 << 1;
pub const VRING_DESC_F_INDIRECT: u16 = 1 << 2;

pub const VRING_AVAIL_F_NO_INTERRUPT: u16 = 1 << 0;

/// Maximum descriptors walked per chain (guards against malformed guest rings).
const MAX_CHAIN_LEN: usize = 1024;

/// Single resolved guest buffer descriptor inside a [`DescriptorChain`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Descriptor {
    pub addr: u64,
    pub len: u32,
    /// `true` if the device writes into this buffer (`VRING_DESC_F_WRITE`).
    pub write: bool,
}

/// One popped available descriptor chain ready for device processing.
#[derive(Clone, Debug)]
pub struct DescriptorChain {
    /// Head descriptor table index (returned to the guest in the used ring).
    pub head: u16,
    /// Flattened descriptor list (indirect tables already expanded).
    pub descs: Vec<Descriptor>,
}

/// Split virtqueue configuration and runtime ring cursors.
#[derive(Clone, Debug)]
pub struct Virtqueue {
    pub max_size: u16,
    pub size: u16,
    pub ready: bool,
    pub desc_table: u64,
    pub avail_ring: u64,
    pub used_ring: u64,
    pub next_avail: u16,
    pub next_used: u16,
    pub event_idx: bool,
}

impl Virtqueue {
    pub fn new(max_size: u16) -> Self {
        Self {
            max_size,
            size: max_size,
            ready: false,
            desc_table: 0,
            avail_ring: 0,
            used_ring: 0,
            next_avail: 0,
            next_used: 0,
            event_idx: false,
        }
    }

    pub fn reset(&mut self) {
        self.size = self.max_size;
        self.ready = false;
        self.desc_table = 0;
        self.avail_ring = 0;
        self.used_ring = 0;
        self.next_avail = 0;
        self.next_used = 0;
        self.event_idx = false;
    }

    /// Check whether the guest has placed at least one unconsumed descriptor in the available ring.
    pub fn has_avail(&self, mem: &GuestMemory) -> bool {
        self.avail_count(mem) > 0
    }

    /// Return the number of unconsumed available chains currently visible in the available ring
    /// (clamped to `self.size`). Establishes `Acquire` ordering with guest descriptor writes.
    pub fn avail_count(&self, mem: &GuestMemory) -> u16 {
        if !self.ready || self.size == 0 || !self.size.is_power_of_two() {
            return 0;
        }
        let Some(idx_gpa) = self.avail_ring.checked_add(2) else {
            return 0;
        };
        let Some(avail_idx) = read_u16_le(mem, idx_gpa) else {
            return 0;
        };
        fence(Ordering::Acquire);
        avail_idx.wrapping_sub(self.next_avail).min(self.size)
    }

    /// Construct a standalone used-ring publisher sharing this queue's ring geometry so worker
    /// pool threads can publish completions while the queue thread pops available chains.
    pub fn used_ring_writer(&self) -> UsedRing {
        UsedRing {
            size: self.size,
            ready: self.ready,
            avail_ring: self.avail_ring,
            used_ring: self.used_ring,
            next_used: self.next_used,
            event_idx: self.event_idx,
        }
    }

    /// Default per-kick batch limit matching the configured ring size (at least 1).
    #[inline]
    pub fn max_batch_size(&self) -> u32 {
        u32::from(self.size.max(1))
    }

    /// Update the `avail_event` notification threshold when `EVENT_IDX` is negotiated so the
    /// guest notifies us on the next newly posted descriptor.
    pub fn arm_notification(&self, mem: &GuestMemory) {
        if self.ready
            && self.event_idx
            && self.size > 0
            && let Some(avail_event_gpa) = self.used_ring.checked_add(4 + 8 * u64::from(self.size))
        {
            let _ = write_u16_le(mem, avail_event_gpa, self.next_avail);
            fence(Ordering::SeqCst);
        }
    }

    /// Drain up to `max_batch` available descriptor chains, stopping early if `should_stop()`
    /// becomes `true`. Returns the number of chains processed.
    pub fn drain_avail_bounded<S, F>(
        &mut self,
        mem: &GuestMemory,
        max_batch: u32,
        mut should_stop: S,
        mut f: F,
    ) -> u32
    where
        S: FnMut() -> bool,
        F: FnMut(&mut Self, DescriptorChain),
    {
        let limit = max_batch.max(1);
        let mut processed = 0u32;
        while processed < limit && !should_stop() {
            let Some(chain) = self.pop_avail(mem) else {
                break;
            };
            f(self, chain);
            processed += 1;
        }
        processed
    }

    /// Pop the next available descriptor chain from guest RAM into caller-provided scratch `descs`
    /// (zero heap allocations once warmed), expanding `VRING_DESC_F_INDIRECT`. Returns the chain's
    /// head descriptor index on success.
    pub fn pop_avail_into(&mut self, mem: &GuestMemory, descs: &mut Vec<Descriptor>) -> Option<u16> {
        descs.clear();
        if !self.ready || self.size == 0 || !self.size.is_power_of_two() {
            return None;
        }
        let avail_idx = read_u16_le(mem, self.avail_ring.checked_add(2)?)?;
        fence(Ordering::Acquire);
        if avail_idx == self.next_avail {
            return None;
        }

        let mask = self.size - 1;
        let ring_slot = self.next_avail & mask;
        let head = read_u16_le(mem, self.avail_ring.checked_add(4 + 2 * u64::from(ring_slot))?)?;
        self.next_avail = self.next_avail.wrapping_add(1);

        if head >= self.size {
            return None;
        }

        let mut idx = head;
        let mut steps = 0usize;
        let max_direct = usize::from(self.size).min(MAX_CHAIN_LEN);

        loop {
            if steps >= max_direct || idx >= self.size {
                descs.clear();
                return None;
            }
            steps += 1;

            let Some(desc_gpa) = self.desc_table.checked_add(16 * u64::from(idx)) else {
                descs.clear();
                return None;
            };
            let Some((addr, len, flags, next)) = read_raw_desc(mem, desc_gpa) else {
                descs.clear();
                return None;
            };

            if (flags & VRING_DESC_F_INDIRECT) != 0 {
                // VirtIO 1.0 spec 2.7.5.3.1 forbids combining INDIRECT with NEXT.
                if (flags & VRING_DESC_F_NEXT) != 0 {
                    descs.clear();
                    return None;
                }
                // Expand indirect descriptor table at `(addr, len)`.
                let count = (len / 16) as usize;
                if count == 0 || (len % 16) != 0 {
                    descs.clear();
                    return None;
                }
                let mut ind_idx = 0usize;
                let mut ind_steps = 0usize;
                loop {
                    if ind_steps >= count || descs.len() >= MAX_CHAIN_LEN || ind_idx >= count {
                        descs.clear();
                        return None;
                    }
                    ind_steps += 1;
                    let Some(ind_gpa) = addr.checked_add((ind_idx as u64) * 16) else {
                        descs.clear();
                        return None;
                    };
                    let Some((ia, il, iflags, inext)) = read_raw_desc(mem, ind_gpa) else {
                        descs.clear();
                        return None;
                    };
                    if (iflags & VRING_DESC_F_INDIRECT) != 0 {
                        descs.clear();
                        return None;
                    }
                    descs.push(Descriptor { addr: ia, len: il, write: (iflags & VRING_DESC_F_WRITE) != 0 });
                    if (iflags & VRING_DESC_F_NEXT) != 0 {
                        ind_idx = usize::from(inext);
                    } else {
                        break;
                    }
                }
                break;
            }

            if descs.len() >= MAX_CHAIN_LEN {
                descs.clear();
                return None;
            }
            descs.push(Descriptor { addr, len, write: (flags & VRING_DESC_F_WRITE) != 0 });
            if (flags & VRING_DESC_F_NEXT) != 0 {
                idx = next;
            } else {
                break;
            }
        }

        Some(head)
    }

    /// Pop the next available descriptor chain from guest RAM, expanding `VRING_DESC_F_INDIRECT`.
    pub fn pop_avail(&mut self, mem: &GuestMemory) -> Option<DescriptorChain> {
        let mut descs = Vec::with_capacity(8);
        let head = self.pop_avail_into(mem, &mut descs)?;
        Some(DescriptorChain { head, descs })
    }

    /// Write a completed entry `(head, len)` into the used ring and advance `used.idx` without
    /// evaluating interrupt suppression yet (for batching multiple completions).
    pub fn push_used_no_notify(&mut self, mem: &GuestMemory, head: u16, len: u32) {
        if !self.ready || self.size == 0 || !self.size.is_power_of_two() {
            return;
        }
        let mask = self.size - 1;
        let slot = self.next_used & mask;
        let Some(elem_gpa) = self.used_ring.checked_add(4 + 8 * u64::from(slot)) else {
            return;
        };
        let Some(len_gpa) = elem_gpa.checked_add(4) else {
            return;
        };
        let Some(used_idx_gpa) = self.used_ring.checked_add(2) else {
            return;
        };
        let _ = mem.write_u32_le(elem_gpa, u32::from(head));
        let _ = mem.write_u32_le(len_gpa, len);
        fence(Ordering::Release);
        self.next_used = self.next_used.wrapping_add(1);
        let _ = write_u16_le(mem, used_idx_gpa, self.next_used);
    }

    /// Evaluate whether the guest requires an interrupt for used entries in `old_used..self.next_used`.
    pub fn should_notify_since(&self, mem: &GuestMemory, old_used: u16) -> bool {
        if !self.ready || self.size == 0 || old_used == self.next_used {
            return false;
        }
        fence(Ordering::SeqCst);
        if self.event_idx {
            let Some(used_event_gpa) = self.avail_ring.checked_add(4 + 2 * u64::from(self.size)) else {
                return true;
            };
            let Some(used_event) = read_u16_le(mem, used_event_gpa) else {
                return true;
            };
            // VirtIO spec 2.7.7.2: vring_need_event(event_idx, new_idx, old_idx)
            self.next_used.wrapping_sub(used_event).wrapping_sub(1) < self.next_used.wrapping_sub(old_used)
        } else {
            let Some(flags) = read_u16_le(mem, self.avail_ring) else {
                return true;
            };
            (flags & VRING_AVAIL_F_NO_INTERRUPT) == 0
        }
    }

    /// Push a single completed entry into the used ring and return whether to raise an interrupt.
    pub fn push_used(&mut self, mem: &GuestMemory, head: u16, len: u32) -> bool {
        let old = self.next_used;
        self.push_used_no_notify(mem, head, len);
        self.should_notify_since(mem, old)
    }
}

/// Standalone used-ring writer split from a [`Virtqueue`] for lock-protected completion
/// publishing from parallel I/O pool workers.
#[derive(Clone, Debug)]
pub struct UsedRing {
    size: u16,
    ready: bool,
    avail_ring: u64,
    used_ring: u64,
    pub next_used: u16,
    event_idx: bool,
}

impl UsedRing {
    /// Write a completed `(head, len)` element and advance `used.idx` without evaluating IRQ suppression.
    pub fn push_used_no_notify(&mut self, mem: &GuestMemory, head: u16, len: u32) {
        if !self.ready || self.size == 0 || !self.size.is_power_of_two() {
            return;
        }
        let mask = self.size - 1;
        let slot = self.next_used & mask;
        let Some(elem_gpa) = self.used_ring.checked_add(4 + 8 * u64::from(slot)) else {
            return;
        };
        let Some(len_gpa) = elem_gpa.checked_add(4) else {
            return;
        };
        let Some(used_idx_gpa) = self.used_ring.checked_add(2) else {
            return;
        };
        let _ = mem.write_u32_le(elem_gpa, u32::from(head));
        let _ = mem.write_u32_le(len_gpa, len);
        fence(Ordering::Release);
        self.next_used = self.next_used.wrapping_add(1);
        let _ = write_u16_le(mem, used_idx_gpa, self.next_used);
    }

    /// Evaluate whether the guest requires an interrupt for used entries in `old_used..self.next_used`.
    pub fn should_notify_since(&self, mem: &GuestMemory, old_used: u16) -> bool {
        if !self.ready || self.size == 0 || old_used == self.next_used {
            return false;
        }
        fence(Ordering::SeqCst);
        if self.event_idx {
            let Some(used_event_gpa) = self.avail_ring.checked_add(4 + 2 * u64::from(self.size)) else {
                return true;
            };
            let Some(used_event) = read_u16_le(mem, used_event_gpa) else {
                return true;
            };
            self.next_used.wrapping_sub(used_event).wrapping_sub(1) < self.next_used.wrapping_sub(old_used)
        } else {
            let Some(flags) = read_u16_le(mem, self.avail_ring) else {
                return true;
            };
            (flags & VRING_AVAIL_F_NO_INTERRUPT) == 0
        }
    }
}

#[inline]
fn read_u16_le(mem: &GuestMemory, gpa: u64) -> Option<u16> {
    let mut b = [0u8; 2];
    mem.read_bytes(gpa, &mut b)?;
    Some(u16::from_le_bytes(b))
}

#[inline]
fn write_u16_le(mem: &GuestMemory, gpa: u64, val: u16) -> Option<()> {
    mem.write_bytes(gpa, &val.to_le_bytes())
}

#[inline]
fn read_raw_desc(mem: &GuestMemory, gpa: u64) -> Option<(u64, u32, u16, u16)> {
    let mut raw = [0u8; 16];
    mem.read_bytes(gpa, &mut raw)?;
    let addr = u64::from_le_bytes(raw[0..8].try_into().unwrap());
    let len = u32::from_le_bytes(raw[8..12].try_into().unwrap());
    let flags = u16::from_le_bytes(raw[12..14].try_into().unwrap());
    let next = u16::from_le_bytes(raw[14..16].try_into().unwrap());
    Some((addr, len, flags, next))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{HOST_PAGE_SIZE, RAM_BASE};

    fn write_desc(mem: &GuestMemory, table: u64, idx: u16, addr: u64, len: u32, flags: u16, next: u16) {
        let gpa = table + 16 * u64::from(idx);
        let mut raw = [0u8; 16];
        raw[0..8].copy_from_slice(&addr.to_le_bytes());
        raw[8..12].copy_from_slice(&len.to_le_bytes());
        raw[12..14].copy_from_slice(&flags.to_le_bytes());
        raw[14..16].copy_from_slice(&next.to_le_bytes());
        mem.write_bytes(gpa, &raw).unwrap();
    }

    #[test]
    fn virtqueue_handles_indirect_descriptors_and_event_idx_notifications() {
        let mem = GuestMemory::new_shm(RAM_BASE, 4 * HOST_PAGE_SIZE).unwrap();
        let desc_gpa = RAM_BASE;
        let avail_gpa = RAM_BASE + 0x1000;
        let used_gpa = RAM_BASE + 0x2000;
        let ind_gpa = RAM_BASE + 0x3000;

        let mut q = Virtqueue::new(16);
        q.desc_table = desc_gpa;
        q.avail_ring = avail_gpa;
        q.used_ring = used_gpa;
        q.ready = true;
        q.event_idx = true;

        // Build a 2-entry indirect table at ind_gpa.
        write_desc(&mem, ind_gpa, 0, RAM_BASE + 0x4000, 16, VRING_DESC_F_NEXT, 1);
        write_desc(&mem, ind_gpa, 1, RAM_BASE + 0x4100, 512, VRING_DESC_F_WRITE, 0);
        // Main descriptor 3 points to the indirect table.
        write_desc(&mem, desc_gpa, 3, ind_gpa, 32, VRING_DESC_F_INDIRECT, 0);

        // Publish head 3 in avail ring.
        write_u16_le(&mem, avail_gpa + 4, 3).unwrap();
        write_u16_le(&mem, avail_gpa + 2, 1).unwrap();
        // Guest requests interrupt on used_event == 0.
        write_u16_le(&mem, avail_gpa + 4 + 2 * 16, 0).unwrap();

        let chain = q.pop_avail(&mem).expect("pop indirect chain");
        assert_eq!(chain.head, 3);
        assert_eq!(chain.descs.len(), 2);
        assert_eq!(chain.descs[0], Descriptor { addr: RAM_BASE + 0x4000, len: 16, write: false });
        assert_eq!(chain.descs[1], Descriptor { addr: RAM_BASE + 0x4100, len: 512, write: true });
        assert!(q.pop_avail(&mem).is_none());

        // First completion crosses used_event = 0 -> notify = true.
        assert!(q.push_used(&mem, chain.head, 512));
        assert_eq!(read_u16_le(&mem, used_gpa + 2), Some(1));
        assert_eq!(mem.read_u32_le(used_gpa + 4), Some(3));
        assert_eq!(mem.read_u32_le(used_gpa + 8), Some(512));

        // Second completion with used_event still 0 -> notify = false (suppressed!).
        assert!(!q.push_used(&mem, 0, 1));
    }

    #[test]
    fn virtqueue_bounded_drain_stop_and_malformed_chain_rejection() {
        let mem = GuestMemory::new_shm(RAM_BASE, 4 * HOST_PAGE_SIZE).unwrap();
        let desc_gpa = RAM_BASE;
        let avail_gpa = RAM_BASE + 0x1000;
        let used_gpa = RAM_BASE + 0x2000;

        let mut q = Virtqueue::new(16);
        q.desc_table = desc_gpa;
        q.avail_ring = avail_gpa;
        q.used_ring = used_gpa;
        q.ready = true;

        // Valid single descriptor 0, plus cyclic direct pair (1 -> 2 -> 1), plus INDIRECT|NEXT (3).
        write_desc(&mem, desc_gpa, 0, RAM_BASE + 0x4000, 64, 0, 0);
        write_desc(&mem, desc_gpa, 1, RAM_BASE + 0x4000, 64, VRING_DESC_F_NEXT, 2);
        write_desc(&mem, desc_gpa, 2, RAM_BASE + 0x4000, 64, VRING_DESC_F_NEXT, 1);
        write_desc(&mem, desc_gpa, 3, RAM_BASE + 0x3000, 16, VRING_DESC_F_INDIRECT | VRING_DESC_F_NEXT, 0);

        for slot in 0..10u64 {
            write_u16_le(&mem, avail_gpa + 4 + 2 * slot, 0).unwrap();
        }
        write_u16_le(&mem, avail_gpa + 2, 10).unwrap();

        // Batch cap stops at 4 even though 10 are queued.
        let n = q.drain_avail_bounded(&mem, 4, || false, |_, _| {});
        assert_eq!(n, 4);

        // Stop check stops cleanly after 2 more.
        let seen = std::cell::Cell::new(0u32);
        let n2 = q.drain_avail_bounded(
            &mem,
            16,
            || seen.get() >= 2,
            |_, _| {
                seen.set(seen.get() + 1);
            },
        );
        assert_eq!(n2, 2);

        // Cyclic direct chain and INDIRECT|NEXT are both rejected cleanly.
        write_u16_le(&mem, avail_gpa + 4 + 2 * 6, 1).unwrap();
        write_u16_le(&mem, avail_gpa + 4 + 2 * 7, 3).unwrap();
        assert!(q.pop_avail(&mem).is_none());
        assert!(q.pop_avail(&mem).is_none());

        // Wrapping avail_ring GPA does not panic or wrap into RAM.
        q.avail_ring = u64::MAX - 1;
        assert!(!q.has_avail(&mem));
        assert!(q.pop_avail(&mem).is_none());
    }

    #[test]
    fn virtqueue_pop_avail_into_reuses_scratch_and_used_ring_writer_matches() {
        let mem = GuestMemory::new_shm(RAM_BASE, 4 * HOST_PAGE_SIZE).unwrap();
        let desc_gpa = RAM_BASE;
        let avail_gpa = RAM_BASE + 0x1000;
        let used_gpa = RAM_BASE + 0x2000;

        let mut q = Virtqueue::new(16);
        q.desc_table = desc_gpa;
        q.avail_ring = avail_gpa;
        q.used_ring = used_gpa;
        q.ready = true;

        write_desc(&mem, desc_gpa, 0, RAM_BASE + 0x3000, 16, VRING_DESC_F_NEXT, 1);
        write_desc(&mem, desc_gpa, 1, RAM_BASE + 0x3100, 512, VRING_DESC_F_WRITE, 0);

        let mut scratch = Vec::with_capacity(8);
        let init_ptr = scratch.as_ptr();
        let init_cap = scratch.capacity();
        let mut used_writer = q.used_ring_writer();

        for i in 1..=64u16 {
            let slot = (i - 1) & 15;
            write_u16_le(&mem, avail_gpa + 4 + 2 * u64::from(slot), 0).unwrap();
            write_u16_le(&mem, avail_gpa + 2, i).unwrap();
            assert_eq!(q.avail_count(&mem), 1);

            let head = q.pop_avail_into(&mem, &mut scratch).expect("pop chain into scratch");
            assert_eq!(head, 0);
            assert_eq!(scratch.len(), 2);
            assert_eq!(scratch.as_ptr(), init_ptr, "scratch Vec must not reallocate");
            assert_eq!(scratch.capacity(), init_cap);

            let old = used_writer.next_used;
            used_writer.push_used_no_notify(&mem, head, 512);
            assert!(used_writer.should_notify_since(&mem, old));
        }
        assert_eq!(read_u16_le(&mem, used_gpa + 2), Some(64));
    }
}
