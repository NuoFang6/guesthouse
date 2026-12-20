// SPDX-License-Identifier: GPL-2.0-or-later
//! Multi-queue BAR 4 SHM packet ring engine and GSO/TSO TCP segmentation
//! for Service 5 (`KOSM_BUS_SVC_NET`).

use crate::HostCallbacks;
use crate::shm::ShmRegion;
use guesthouse_kosm_bus_proto::{
    KOSM_BUS_MSIX_NET_RX_BASE, KOSM_BUS_MSIX_NET_TX_BASE, KOSM_BUS_RING_F_GUEST_TO_HOST,
    KOSM_BUS_RING_F_HOST_TO_GUEST, KOSM_BUS_RING_F_IRQ_COALESCE, KOSM_BUS_RING_MAGIC, KOSM_BUS_RING_VERSION,
    KOSM_BUS_SVC_NET, KOSM_IRQ_ALWAYS, KOSM_NET_ARENA_ALIGN, KOSM_NET_ARENAS_BASE_OFF,
    KOSM_NET_DESC_F_DATA_VALID, KOSM_NET_DESC_F_GSO_TCPV4, KOSM_NET_DESC_F_GSO_TCPV6,
    KOSM_NET_DESC_F_WRAPPED, KOSM_NET_MIN_FRAME_LEN, KOSM_NET_RING_CTRL_OFF, KOSM_NET_RING_DESC_OFF,
    KOSM_NET_RING_ENTRIES, KOSM_NET_RING_REGION_SIZE, KosmNetDesc, KosmRingHdr, RingGeometry,
    dekker_clear_sleeping, dekker_mark_sleeping, dekker_try_wake, doorbell_offset, irq_try_fire,
    net_rx_queue, net_rx_ring_offset, net_tx_queue, net_tx_ring_offset,
};
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Maximum Ethernet frame size accepted from guest descriptors (65535 B IP + 14 B Eth + margin).
pub(crate) const MAX_ACCEPT_FRAME_LEN: usize = 65_550;

/// Maximum descriptors drained from a single TX ring in one batch turn.
pub(crate) const TX_BATCH_LIMIT: usize = 64;

/// Maximum descriptors produced into RX rings before forcing an MSI-X batch flush.
pub(crate) const RX_BATCH_LIMIT: usize = 64;

/// Minimum allowed TCP GSO/TSO MSS (RFC 879 standard floor; rejects small-MSS amplification).
pub(crate) const MIN_GSO_MSS: usize = 536;

/// Maximum TCP segments permitted from a single GSO/TSO super-frame.
pub(crate) const MAX_GSO_SEGMENTS: usize = 64;

/// Maximum total frames/segments emitted in a single `drain_guest_tx_batch()` turn.
pub(crate) const MAX_BATCH_SEGMENTS: usize = 256;

/// Reason a GSO/TSO descriptor was dropped before segmentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GsoError {
    /// `gso_size == 0` or `gso_size < MIN_GSO_MSS` while a GSO flag is set.
    SmallMss,
    /// Super-frame would expand into more than `MAX_GSO_SEGMENTS` segments.
    TooManySegments,
    /// Descriptor carries conflicting GSO flags or invalid IP/TCP header framing.
    MalformedFrame,
}

/// Control decision returned by the `drain_tx` frame callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TxDrainAction {
    /// Frame was accepted; advance descriptor tail and count as good.
    Consumed,
    /// Descriptor violated protocol bounds (e.g. GSO MSS/segments); consume and count as drop.
    DropInvalid,
    /// Batch segment budget reached; leave descriptor in ring for the next loop turn.
    StopBatch,
}

#[inline]
pub(crate) fn align_arena_len(len: usize) -> Option<u32> {
    let align = KOSM_NET_ARENA_ALIGN as usize;
    let rounded = len.checked_add(align - 1)? & !(align - 1);
    u32::try_from(rounded).ok()
}

/// Initializes a single Net TX or RX ring region (`KosmRingHdr` + `KosmNetRingCtrl`).
pub(crate) fn init_net_ring(shm: &ShmRegion, ring_off: u32, queue_id: u32, msix_vector: u16, is_tx: bool) {
    let hdr = shm.ring_hdr_at(ring_off as usize);
    hdr.head.store(0, Ordering::Relaxed);
    hdr.prod_sleeping.store(0, Ordering::Relaxed);
    hdr.prod_epoch.store(0, Ordering::Relaxed);
    hdr.prod_kicks.store(0, Ordering::Relaxed);
    hdr.prod_full.store(0, Ordering::Relaxed);

    hdr.tail.store(0, Ordering::Relaxed);
    hdr.cons_sleeping.store(1, Ordering::Relaxed);
    hdr.irq_state.store(KOSM_IRQ_ALWAYS, Ordering::Relaxed);
    hdr.epoch.store(1, Ordering::Relaxed);
    hdr.cons_flags.store(0, Ordering::Relaxed);
    hdr.cons_irqs.store(0, Ordering::Relaxed);
    hdr.cons_batches.store(0, Ordering::Relaxed);

    let ctrl = shm.net_ring_ctrl_at((ring_off + KOSM_NET_RING_CTRL_OFF) as usize);
    ctrl.arena_tail.store(0, Ordering::Relaxed);
    ctrl.packets.store(0, Ordering::Relaxed);
    ctrl.bytes.store(0, Ordering::Relaxed);
    ctrl.drops.store(0, Ordering::Relaxed);

    let dir_flag = if is_tx { KOSM_BUS_RING_F_GUEST_TO_HOST } else { KOSM_BUS_RING_F_HOST_TO_GUEST };

    let geom = RingGeometry {
        magic: KOSM_BUS_RING_MAGIC,
        version: KOSM_BUS_RING_VERSION,
        service_id: KOSM_BUS_SVC_NET,
        queue_id,
        capacity: u32::from(KOSM_NET_RING_ENTRIES),
        entry_size: size_of::<KosmNetDesc>() as u32,
        desc_offset: KOSM_NET_RING_DESC_OFF,
        data_offset: 0,
        data_size: 0,
        flags: KOSM_BUS_RING_F_IRQ_COALESCE | dir_flag,
        msix_vector: u32::from(msix_vector),
        doorbell_offset: doorbell_offset(KOSM_BUS_SVC_NET, queue_id).expect("net doorbell offset in range"),
        region_size: u64::from(KOSM_NET_RING_REGION_SIZE),
    };
    debug_assert_eq!(geom.validate(), Ok(()));
    hdr.publish_geometry(&geom);
}

#[derive(Clone, Copy)]
struct TxQueueState {
    q: u32,
    ring_off: usize,
    ctrl_off: usize,
    desc_base_off: usize,
    arena_off: usize,
    arena_size: u32,
    msix_vector: u32,
    last_arena_tail: u32,
}

#[derive(Clone, Copy)]
struct RxQueueState {
    ring_off: usize,
    ctrl_off: usize,
    desc_base_off: usize,
    arena_off: usize,
    arena_size: u32,
    msix_vector: u32,
    arena_head: u32,
    pending_irqs: usize,
    stalled: bool,
}

/// Metadata parsed alongside a guest TX frame copied into host scratch memory.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TxFrameMeta {
    pub flags: u16,
    pub gso_size: u16,
}

/// Host-side multi-queue SHM ring set (`1..=4` TX/RX pairs).
pub(crate) struct NetRingSet {
    shm: Arc<ShmRegion>,
    callbacks: Arc<HostCallbacks>,
    tx: Vec<TxQueueState>,
    rx: Vec<RxQueueState>,
    cap: u64,
    mask: u64,
    tx_cursor: usize,
}

impl NetRingSet {
    pub(crate) fn new(
        shm: Arc<ShmRegion>,
        callbacks: Arc<HostCallbacks>,
        num_queues: u16,
        arena_size: u32,
    ) -> Self {
        let count = usize::from(num_queues);
        let mut tx = Vec::with_capacity(count);
        let mut rx = Vec::with_capacity(count);

        for q in 0..u32::from(num_queues) {
            let tx_ring = net_tx_ring_offset(q).expect("valid tx queue");
            let rx_ring = net_rx_ring_offset(q).expect("valid rx queue");
            let tx_arena = KOSM_NET_ARENAS_BASE_OFF + q * arena_size;
            let rx_arena = KOSM_NET_ARENAS_BASE_OFF + (u32::from(num_queues) + q) * arena_size;

            tx.push(TxQueueState {
                q,
                ring_off: tx_ring as usize,
                ctrl_off: (tx_ring + KOSM_NET_RING_CTRL_OFF) as usize,
                desc_base_off: (tx_ring + KOSM_NET_RING_DESC_OFF) as usize,
                arena_off: tx_arena as usize,
                arena_size,
                msix_vector: u32::from(KOSM_BUS_MSIX_NET_TX_BASE) + q,
                last_arena_tail: 0,
            });

            rx.push(RxQueueState {
                ring_off: rx_ring as usize,
                ctrl_off: (rx_ring + KOSM_NET_RING_CTRL_OFF) as usize,
                desc_base_off: (rx_ring + KOSM_NET_RING_DESC_OFF) as usize,
                arena_off: rx_arena as usize,
                arena_size,
                msix_vector: u32::from(KOSM_BUS_MSIX_NET_RX_BASE) + q,
                arena_head: 0,
                pending_irqs: 0,
                stalled: false,
            });
        }

        let cap = u64::from(KOSM_NET_RING_ENTRIES);
        Self { shm, callbacks, tx, rx, cap, mask: cap - 1, tx_cursor: 0 }
    }

    #[inline]
    pub(crate) fn num_queues(&self) -> usize {
        self.rx.len()
    }

    #[inline]
    fn tx_hdr(&self, q: usize) -> &KosmRingHdr {
        self.shm.ring_hdr_at(self.tx[q].ring_off)
    }

    #[inline]
    fn rx_hdr(&self, q: usize) -> &KosmRingHdr {
        self.shm.ring_hdr_at(self.rx[q].ring_off)
    }

    /// Reads one `KosmNetDesc` by value from shared memory (eliminating TOCTOU).
    #[inline]
    fn read_desc(&self, desc_base_off: usize, index: u64) -> KosmNetDesc {
        let slot = (index & self.mask) as usize;
        let off = desc_base_off + slot * size_of::<KosmNetDesc>();
        let ptr = self.shm.ptr_at(off, size_of::<KosmNetDesc>()).expect("net desc slot within SHM bounds");
        // SAFETY: `desc_base_off` is 64-byte aligned, `KosmNetDesc` is 32 B / 8 B aligned
        // plain-old-data, and volatile read snapshots the guest descriptor without aliasing.
        unsafe { std::ptr::read_volatile(ptr.cast::<KosmNetDesc>()) }
    }

    /// Writes one `KosmNetDesc` into a host-owned RX ring slot before publishing `head`.
    #[inline]
    fn write_desc(&self, desc_base_off: usize, index: u64, desc: KosmNetDesc) {
        let slot = (index & self.mask) as usize;
        let off = desc_base_off + slot * size_of::<KosmNetDesc>();
        let ptr = self.shm.ptr_at(off, size_of::<KosmNetDesc>()).expect("net desc slot within SHM bounds");
        // SAFETY: `off` is within mapped SHM and 8-byte aligned; host is sole writer before
        // `rx_hdr.head` release store.
        unsafe { std::ptr::write_volatile(ptr.cast::<KosmNetDesc>(), desc) };
    }

    /// Clears `cons_sleeping` on all TX rings before draining.
    pub(crate) fn clear_tx_sleeping(&self) {
        for q in 0..self.tx.len() {
            dekker_clear_sleeping(&self.tx_hdr(q).cons_sleeping);
        }
    }

    /// Arms Dekker `cons_sleeping = 1` on all TX rings and re-checks for newly produced TX work.
    /// Returns `true` if any TX queue has pending descriptors (caller must NOT sleep).
    pub(crate) fn prepare_sleep_check_tx(&self) -> bool {
        for q in 0..self.tx.len() {
            let hdr = self.tx_hdr(q);
            dekker_mark_sleeping(&hdr.cons_sleeping);
        }
        for q in 0..self.tx.len() {
            let hdr = self.tx_hdr(q);
            let head = hdr.head.load(Ordering::Acquire);
            let tail = hdr.tail.load(Ordering::Relaxed);
            if head != tail {
                self.clear_tx_sleeping();
                return true;
            }
        }
        false
    }

    /// Clears `prod_sleeping` on RX queue `q` when an RX replenish doorbell arrives.
    pub(crate) fn on_rx_replenish(&mut self, q: usize) {
        if q < self.rx.len() {
            dekker_clear_sleeping(&self.rx_hdr(q).prod_sleeping);
            self.rx[q].stalled = false;
        }
    }

    /// Resets host-local cursors and bumps epochs on all rings.
    pub(crate) fn reset_all(&mut self) {
        for q in 0..self.tx.len() {
            let tx_ring = self.tx[q].ring_off as u32;
            let rx_ring = self.rx[q].ring_off as u32;
            let q_u32 = self.tx[q].q;
            let tx_q = net_tx_queue(q_u32).expect("valid tx queue");
            let rx_q = net_rx_queue(q_u32).expect("valid rx queue");

            let prev_tx_epoch = self.tx_hdr(q).epoch.load(Ordering::Relaxed);
            let prev_rx_epoch = self.rx_hdr(q).epoch.load(Ordering::Relaxed);

            init_net_ring(&self.shm, tx_ring, tx_q, (KOSM_BUS_MSIX_NET_TX_BASE as u32 + q_u32) as u16, true);
            init_net_ring(&self.shm, rx_ring, rx_q, (KOSM_BUS_MSIX_NET_RX_BASE as u32 + q_u32) as u16, false);

            self.tx_hdr(q).epoch.store(prev_tx_epoch.wrapping_add(1).max(1), Ordering::Release);
            self.rx_hdr(q).epoch.store(prev_rx_epoch.wrapping_add(1).max(1), Ordering::Release);

            self.tx[q].last_arena_tail = 0;
            self.rx[q].arena_head = 0;
            self.rx[q].pending_irqs = 0;
            self.rx[q].stalled = false;
        }
    }

    /// Drains up to `TX_BATCH_LIMIT` frames per queue across all TX queues in round-robin order.
    ///
    /// Copies each validated frame into `scratch` (avoiding aliasing guest-mutable SHM) and
    /// invokes `on_frame(frame_slice, meta)`. Updates `ctrl.arena_tail`, `hdr.tail`, and wakes
    /// any stopped guest TX queue via `MSIX_NET_TX_BASE + q`.
    ///
    /// Returns `(total_consumed, hit_batch_stop)`.
    pub(crate) fn drain_tx<F>(&mut self, scratch: &mut Vec<u8>, mut on_frame: F) -> (usize, bool)
    where
        F: FnMut(&[u8], TxFrameMeta) -> TxDrainAction,
    {
        let nq = self.tx.len();
        if nq == 0 {
            return (0, false);
        }
        let mut total_consumed = 0usize;
        let mut hit_stop = false;
        let start_q = self.tx_cursor % nq;
        self.tx_cursor = (start_q + 1) % nq;

        for offset in 0..nq {
            let q = (start_q + offset) % nq;
            let (drained, stopped) = self.drain_tx_queue(q, TX_BATCH_LIMIT, scratch, &mut on_frame);
            total_consumed += drained;
            if stopped {
                hit_stop = true;
                break;
            }
        }
        (total_consumed, hit_stop)
    }

    fn drain_tx_queue<F>(
        &mut self,
        q: usize,
        limit: usize,
        scratch: &mut Vec<u8>,
        on_frame: &mut F,
    ) -> (usize, bool)
    where
        F: FnMut(&[u8], TxFrameMeta) -> TxDrainAction,
    {
        let qs = self.tx[q];
        let hdr = self.shm.ring_hdr_at(qs.ring_off);
        let ctrl = self.shm.net_ring_ctrl_at(qs.ctrl_off);

        let mut tail = hdr.tail.load(Ordering::Relaxed);
        let head = hdr.head.load(Ordering::Acquire);
        let avail = head.wrapping_sub(tail);
        if avail == 0 {
            return (0, false);
        }

        if avail > self.cap {
            // Untrusted guest ring desync: skip safely to `head` and count drop.
            ctrl.drops.fetch_add(1, Ordering::Relaxed);
            hdr.tail.store(head, Ordering::Release);
            return (0, false);
        }

        let to_drain = (avail as usize).min(limit);
        let mut new_arena_tail = qs.last_arena_tail;
        let mut good_packets = 0u64;
        let mut good_bytes = 0u64;
        let mut bad_packets = 0u64;
        let mut consumed = 0usize;
        let mut stopped = false;

        for _ in 0..to_drain {
            let desc = self.read_desc(qs.desc_base_off, tail);

            let data_off = desc.data_off as usize;
            let data_len = desc.data_len as usize;
            let arena_size = qs.arena_size as usize;

            let bounds_ok = data_len >= KOSM_NET_MIN_FRAME_LEN as usize
                && data_len <= MAX_ACCEPT_FRAME_LEN
                && data_off.checked_add(data_len).is_some_and(|end| end <= arena_size)
                && desc.arena_next < qs.arena_size;

            if !bounds_ok {
                tail = tail.wrapping_add(1);
                consumed += 1;
                bad_packets += 1;
                if desc.arena_next < qs.arena_size {
                    new_arena_tail = desc.arena_next;
                }
                continue;
            }

            let Some(src_ptr) = self.shm.ptr_at(qs.arena_off + data_off, data_len) else {
                tail = tail.wrapping_add(1);
                consumed += 1;
                bad_packets += 1;
                continue;
            };

            scratch.clear();
            scratch.reserve(data_len);
            // SAFETY: `src_ptr` covers `data_len` bytes within the mapped BAR 4 SHM slice,
            // and `scratch` has capacity >= `data_len` with non-overlapping host allocation.
            unsafe {
                std::ptr::copy_nonoverlapping(src_ptr, scratch.as_mut_ptr(), data_len);
                scratch.set_len(data_len);
            }

            let meta = TxFrameMeta { flags: desc.flags, gso_size: desc.gso_size };
            match on_frame(scratch.as_slice(), meta) {
                TxDrainAction::Consumed => {
                    tail = tail.wrapping_add(1);
                    consumed += 1;
                    new_arena_tail = desc.arena_next;
                    good_packets += 1;
                    good_bytes += data_len as u64;
                }
                TxDrainAction::DropInvalid => {
                    tail = tail.wrapping_add(1);
                    consumed += 1;
                    new_arena_tail = desc.arena_next;
                    bad_packets += 1;
                }
                TxDrainAction::StopBatch => {
                    stopped = true;
                    break;
                }
            }
        }

        if consumed == 0 {
            return (0, stopped);
        }

        self.tx[q].last_arena_tail = new_arena_tail;

        // Publish arena cursor and descriptor tail once per drained batch.
        ctrl.arena_tail.store(new_arena_tail, Ordering::Release);
        if good_packets > 0 {
            ctrl.packets.fetch_add(good_packets, Ordering::Relaxed);
            ctrl.bytes.fetch_add(good_bytes, Ordering::Relaxed);
        }
        if bad_packets > 0 {
            ctrl.drops.fetch_add(bad_packets, Ordering::Relaxed);
        }
        hdr.tail.store(tail, Ordering::Release);
        hdr.cons_batches.fetch_add(1, Ordering::Relaxed);

        // Wake guest TX queue ONLY if it marked `prod_sleeping` due to ring/arena pressure.
        if dekker_try_wake(&hdr.prod_sleeping) && irq_try_fire(&hdr.irq_state) {
            hdr.cons_irqs.fetch_add(1, Ordering::Relaxed);
            self.callbacks.raise_msix(qs.msix_vector);
        }

        (consumed, stopped)
    }

    /// Checks whether RX queue `q` has at least one free descriptor and `frame_len` bytes
    /// available in its circular arena.
    pub(crate) fn can_push_rx(&self, q: usize, frame_len: usize) -> bool {
        let Some(qs) = self.rx.get(q) else {
            return false;
        };
        if frame_len < KOSM_NET_MIN_FRAME_LEN as usize || frame_len > MAX_ACCEPT_FRAME_LEN {
            return false;
        }
        let Some(aligned) = align_arena_len(frame_len) else {
            return false;
        };
        let hdr = self.shm.ring_hdr_at(qs.ring_off);
        let head = hdr.head.load(Ordering::Relaxed);
        let tail = hdr.tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= self.cap {
            return false;
        }
        let ctrl = self.shm.net_ring_ctrl_at(qs.ctrl_off);
        let arena_tail = ctrl.arena_tail.load(Ordering::Acquire);
        alloc_arena_slot(qs.arena_head, arena_tail, qs.arena_size, aligned).is_some()
    }

    /// Enqueues one Ethernet frame into RX queue `q` with `KOSM_NET_DESC_F_DATA_VALID` set.
    ///
    /// Returns `Ok(())` on success or `Err(())` if the RX ring or arena is currently full
    /// (in which case Dekker `prod_sleeping` is armed so the guest RX NAPI wakes the host).
    pub(crate) fn push_rx(&mut self, q: usize, frame: &[u8]) -> Result<(), ()> {
        let frame_len = frame.len();
        if q >= self.rx.len()
            || frame_len < KOSM_NET_MIN_FRAME_LEN as usize
            || frame_len > MAX_ACCEPT_FRAME_LEN
        {
            return Err(());
        }
        let aligned = align_arena_len(frame_len).ok_or(())?;

        let qs = self.rx[q];

        let (head, data_off, arena_next, wrapped) = loop {
            let hdr = self.shm.ring_hdr_at(qs.ring_off);
            let ctrl = self.shm.net_ring_ctrl_at(qs.ctrl_off);
            let head = hdr.head.load(Ordering::Relaxed);
            let tail = hdr.tail.load(Ordering::Acquire);
            let used = head.wrapping_sub(tail);
            if used < self.cap {
                let arena_tail = ctrl.arena_tail.load(Ordering::Acquire);
                if let Some((data_off, arena_next, wrapped)) =
                    alloc_arena_slot(qs.arena_head, arena_tail, qs.arena_size, aligned)
                {
                    break (head, data_off, arena_next, wrapped);
                }
            }

            // Dekker protocol: flush pending frames, arm prod_sleeping with SeqCst fence,
            // then re-check once before declaring the RX ring stalled so we can never miss
            // a guest NAPI drain that raced right before prod_sleeping was stored.
            self.flush_rx_irq_queue(q);
            let hdr = self.shm.ring_hdr_at(qs.ring_off);
            let ctrl = self.shm.net_ring_ctrl_at(qs.ctrl_off);
            dekker_mark_sleeping(&hdr.prod_sleeping);

            let tail2 = hdr.tail.load(Ordering::Acquire);
            let arena_tail2 = ctrl.arena_tail.load(Ordering::Acquire);
            if head.wrapping_sub(tail2) < self.cap
                && alloc_arena_slot(qs.arena_head, arena_tail2, qs.arena_size, aligned).is_some()
            {
                dekker_clear_sleeping(&hdr.prod_sleeping);
                continue;
            }

            hdr.prod_full.fetch_add(1, Ordering::Relaxed);
            self.rx[q].stalled = true;
            return Err(());
        };

        let hdr = self.shm.ring_hdr_at(qs.ring_off);
        let ctrl = self.shm.net_ring_ctrl_at(qs.ctrl_off);

        let dst_ptr = self.shm.ptr_at(qs.arena_off + data_off as usize, frame_len).ok_or(())?;
        // SAFETY: `dst_ptr` lies inside the producer-owned unoccupied arena span before `head`
        // is advanced with `Release` ordering; `frame` is a disjoint host slice.
        unsafe {
            std::ptr::copy_nonoverlapping(frame.as_ptr(), dst_ptr, frame_len);
        }

        let mut flags = KOSM_NET_DESC_F_DATA_VALID;
        if wrapped {
            flags |= KOSM_NET_DESC_F_WRAPPED;
        }

        let desc = KosmNetDesc {
            data_off,
            data_len: frame_len as u32,
            arena_next,
            flags,
            hdr_len: 0,
            csum_start: 0,
            csum_offset: 0,
            gso_size: 0,
            _pad: 0,
            _reserved: 0,
        };
        self.write_desc(qs.desc_base_off, head, desc);

        self.rx[q].arena_head = arena_next;
        self.rx[q].pending_irqs += 1;
        self.rx[q].stalled = false;

        hdr.head.store(head.wrapping_add(1), Ordering::Release);
        ctrl.packets.fetch_add(1, Ordering::Relaxed);
        ctrl.bytes.fetch_add(frame_len as u64, Ordering::Relaxed);

        if self.rx[q].pending_irqs >= RX_BATCH_LIMIT {
            self.flush_rx_irq_queue(q);
        }

        Ok(())
    }

    /// Returns `true` if any RX queue is currently stalled waiting for guest NAPI drain.
    #[allow(dead_code)]
    pub(crate) fn any_rx_stalled(&self) -> bool {
        self.rx.iter().any(|r| r.stalled)
    }

    /// Raises coalesced RX MSI-X for every queue that accumulated frames in this turn.
    pub(crate) fn flush_rx_irqs(&mut self) {
        for q in 0..self.rx.len() {
            if self.rx[q].pending_irqs > 0 {
                self.flush_rx_irq_queue(q);
            }
        }
    }

    fn flush_rx_irq_queue(&mut self, q: usize) {
        if self.rx[q].pending_irqs == 0 {
            return;
        }
        self.rx[q].pending_irqs = 0;
        let qs = self.rx[q];
        let hdr = self.shm.ring_hdr_at(qs.ring_off);
        if irq_try_fire(&hdr.irq_state) {
            hdr.cons_irqs.fetch_add(1, Ordering::Relaxed);
            self.callbacks.raise_msix(qs.msix_vector);
        }
    }

    /// Picks a flow-consistent RX queue index for an outbound Ethernet frame so each TCP
    /// stream stays strictly in order on a single NAPI queue while multi-stream traffic
    /// distributes across queues.
    pub(crate) fn select_rx_queue(&self, frame: &[u8]) -> usize {
        let nq = self.rx.len();
        if nq <= 1 || frame.len() < 34 {
            return 0;
        }
        let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
        match ethertype {
            0x0800 => {
                // IPv4: hash src/dst IP + TCP/UDP ports if present
                let ihl = usize::from(frame[14] & 0x0f) * 4;
                let proto = frame[23];
                if ihl >= 20 && (proto == 6 || proto == 17) && frame.len() >= 14 + ihl + 4 {
                    let src = u32::from_be_bytes([frame[26], frame[27], frame[28], frame[29]]);
                    let dst = u32::from_be_bytes([frame[30], frame[31], frame[32], frame[33]]);
                    let ports = u32::from_be_bytes([
                        frame[14 + ihl],
                        frame[14 + ihl + 1],
                        frame[14 + ihl + 2],
                        frame[14 + ihl + 3],
                    ]);
                    let h = src ^ dst ^ ports ^ (ports >> 16);
                    (h as usize) % nq
                } else {
                    0
                }
            }
            0x86dd => {
                // IPv6: hash lower 32 bits of src/dst + ports if TCP/UDP
                if frame.len() >= 14 + 40 + 4 {
                    let next_hdr = frame[20];
                    if next_hdr == 6 || next_hdr == 17 {
                        let src = u32::from_be_bytes([frame[34], frame[35], frame[36], frame[37]]);
                        let dst = u32::from_be_bytes([frame[50], frame[51], frame[52], frame[53]]);
                        let ports = u32::from_be_bytes([frame[54], frame[55], frame[56], frame[57]]);
                        let h = src ^ dst ^ ports ^ (ports >> 16);
                        (h as usize) % nq
                    } else {
                        0
                    }
                } else {
                    0
                }
            }
            _ => 0,
        }
    }
}

/// Pure circular arena slot allocator shared conceptually with `kosm_net.c`.
///
/// Maintains a strict empty-vs-full invariant: `arena_next` never collides with `arena_tail`
/// on a non-empty ring (`arena_next < arena_tail` whenever behind `arena_tail`), and
/// `arena_next` is always `< arena_size` (wrapping exact-end allocations to `0` iff `arena_tail > 0`).
///
/// Returns `Some((data_off, arena_next, wrapped))` on success.
#[inline]
pub(crate) fn alloc_arena_slot(
    arena_head: u32,
    arena_tail: u32,
    arena_size: u32,
    aligned_len: u32,
) -> Option<(u32, u32, bool)> {
    if aligned_len == 0 || aligned_len >= arena_size || arena_head >= arena_size || arena_tail >= arena_size {
        return None;
    }

    if arena_head >= arena_tail {
        let end = arena_head.checked_add(aligned_len)?;
        if end < arena_size {
            return Some((arena_head, end, false));
        }
        if end == arena_size && arena_tail > 0 {
            return Some((arena_head, 0, false));
        }
        // Wrap to offset 0; strict `<` preserves empty-vs-full distinction.
        if aligned_len < arena_tail {
            return Some((0, aligned_len, true));
        }
        None
    } else {
        let end = arena_head.checked_add(aligned_len)?;
        if end < arena_tail { Some((arena_head, end, false)) } else { None }
    }
}

/// Validates a GSO/TSO descriptor and computes the exact number of Ethernet segments it
/// will produce, without performing any allocations.
pub(crate) fn validate_gso_segment_count(frame: &[u8], meta: TxFrameMeta) -> Result<usize, GsoError> {
    let is_v4 = (meta.flags & KOSM_NET_DESC_F_GSO_TCPV4) != 0;
    let is_v6 = (meta.flags & KOSM_NET_DESC_F_GSO_TCPV6) != 0;
    if !is_v4 && !is_v6 {
        return Ok(1);
    }
    if is_v4 && is_v6 {
        return Err(GsoError::MalformedFrame);
    }
    let mss = usize::from(meta.gso_size);
    if mss < MIN_GSO_MSS {
        return Err(GsoError::SmallMss);
    }
    if frame.len() < 14 {
        return Err(GsoError::MalformedFrame);
    }

    let hdr_len = if is_v4 {
        if frame.len() < 14 + 20 + 20 || u16::from_be_bytes([frame[12], frame[13]]) != 0x0800 {
            return Err(GsoError::MalformedFrame);
        }
        let ihl = usize::from(frame[14] & 0x0f) * 4;
        if ihl < 20 || frame.len() < 14 + ihl + 20 || frame[23] != 6 {
            return Err(GsoError::MalformedFrame);
        }
        let tcp_off = 14 + ihl;
        let tcp_hdr_len = usize::from(frame[tcp_off + 12] >> 4) * 4;
        if tcp_hdr_len < 20 || tcp_off + tcp_hdr_len > frame.len() {
            return Err(GsoError::MalformedFrame);
        }
        tcp_off + tcp_hdr_len
    } else {
        if frame.len() < 14 + 40 + 20 || u16::from_be_bytes([frame[12], frame[13]]) != 0x86dd {
            return Err(GsoError::MalformedFrame);
        }
        if frame[20] != 6 {
            return Err(GsoError::MalformedFrame);
        }
        let tcp_off = 14 + 40;
        let tcp_hdr_len = usize::from(frame[tcp_off + 12] >> 4) * 4;
        if tcp_hdr_len < 20 || tcp_off + tcp_hdr_len > frame.len() {
            return Err(GsoError::MalformedFrame);
        }
        tcp_off + tcp_hdr_len
    };

    let payload_len = frame.len() - hdr_len;
    if payload_len <= mss {
        return Ok(1);
    }
    let segments = payload_len.div_ceil(mss);
    if segments > MAX_GSO_SEGMENTS {
        return Err(GsoError::TooManySegments);
    }
    Ok(segments)
}

/// Splits a Linux GSO/TSO TCPv4 or TCPv6 super-frame into MSS-sized Ethernet frames,
/// invoking `emit(segment)` for each segment.
///
/// Enforces `gso_size >= MIN_GSO_MSS` and `<= MAX_GSO_SEGMENTS` segments per super-frame.
/// Violating GSO descriptors return `Err(GsoError)` with zero segments emitted.
///
/// If the descriptor does not carry GSO flags or the TCP payload already fits in a single
/// segment (`<= gso_size`), `emit(frame)` is called directly with zero copying.
///
/// Because `smoltcp` runs with `tcp: Checksum::None` and `ipv4: Checksum::Tx`, segmenting
/// does not need software payload checksumming.
pub(crate) fn segment_gso_frame<F>(
    frame: &[u8],
    meta: TxFrameMeta,
    seg_buf: &mut Vec<u8>,
    mut emit: F,
) -> Result<usize, GsoError>
where
    F: FnMut(&[u8]),
{
    let is_v4 = (meta.flags & KOSM_NET_DESC_F_GSO_TCPV4) != 0;
    let is_v6 = (meta.flags & KOSM_NET_DESC_F_GSO_TCPV6) != 0;

    if !is_v4 && !is_v6 {
        emit(frame);
        return Ok(1);
    }

    let expected_segments = validate_gso_segment_count(frame, meta)?;
    let mss = usize::from(meta.gso_size);

    if is_v4 {
        let ihl = usize::from(frame[14] & 0x0f) * 4;
        let tcp_off = 14 + ihl;
        let tcp_hdr_len = usize::from(frame[tcp_off + 12] >> 4) * 4;
        let hdr_len = tcp_off + tcp_hdr_len;
        let payload = &frame[hdr_len..];

        if payload.len() <= mss {
            // Ensure IPv4 total_len reflects actual frame size (Linux TSO may leave it 0).
            if let Ok(ip_total) = u16::try_from(frame.len() - 14) {
                if u16::from_be_bytes([frame[16], frame[17]]) == ip_total {
                    emit(frame);
                    return Ok(1);
                }
                seg_buf.clear();
                seg_buf.extend_from_slice(frame);
                seg_buf[16..18].copy_from_slice(&ip_total.to_be_bytes());
                emit(seg_buf.as_slice());
            } else {
                emit(frame);
            }
            return Ok(1);
        }

        let base_ip_id = u16::from_be_bytes([frame[18], frame[19]]);
        let base_seq = u32::from_be_bytes([
            frame[tcp_off + 4],
            frame[tcp_off + 5],
            frame[tcp_off + 6],
            frame[tcp_off + 7],
        ]);
        let orig_flags = frame[tcp_off + 13];

        let mut offset = 0usize;
        let mut seg_idx = 0u16;
        while offset < payload.len() {
            let chunk = (payload.len() - offset).min(mss);
            let is_last = offset + chunk == payload.len();
            let ip_total = (ihl + tcp_hdr_len + chunk) as u16;

            seg_buf.clear();
            seg_buf.reserve(hdr_len + chunk);
            seg_buf.extend_from_slice(&frame[..hdr_len]);
            seg_buf.extend_from_slice(&payload[offset..offset + chunk]);

            seg_buf[16..18].copy_from_slice(&ip_total.to_be_bytes());
            seg_buf[18..20].copy_from_slice(&base_ip_id.wrapping_add(seg_idx).to_be_bytes());
            let seq = base_seq.wrapping_add(offset as u32);
            seg_buf[tcp_off + 4..tcp_off + 8].copy_from_slice(&seq.to_be_bytes());

            let mut seg_flags = orig_flags;
            if !is_last {
                // Clear FIN (0x01) and PSH (0x08) on intermediate segments.
                seg_flags &= !(0x01 | 0x08);
            }
            if seg_idx > 0 {
                // Clear CWR (0x80) on subsequent segments.
                seg_flags &= !0x80;
            }
            seg_buf[tcp_off + 13] = seg_flags;

            emit(seg_buf.as_slice());
            offset += chunk;
            seg_idx = seg_idx.wrapping_add(1);
        }
        return Ok(expected_segments);
    }

    // IPv6 TCP GSO/TSO
    let tcp_off = 14 + 40;
    let tcp_hdr_len = usize::from(frame[tcp_off + 12] >> 4) * 4;
    let hdr_len = tcp_off + tcp_hdr_len;
    let payload = &frame[hdr_len..];

    if payload.len() <= mss {
        if let Ok(ip6_plen) = u16::try_from(frame.len() - 54) {
            if u16::from_be_bytes([frame[18], frame[19]]) == ip6_plen {
                emit(frame);
                return Ok(1);
            }
            seg_buf.clear();
            seg_buf.extend_from_slice(frame);
            seg_buf[18..20].copy_from_slice(&ip6_plen.to_be_bytes());
            emit(seg_buf.as_slice());
        } else {
            emit(frame);
        }
        return Ok(1);
    }

    let base_seq =
        u32::from_be_bytes([frame[tcp_off + 4], frame[tcp_off + 5], frame[tcp_off + 6], frame[tcp_off + 7]]);
    let orig_flags = frame[tcp_off + 13];

    let mut offset = 0usize;
    let mut seg_idx = 0u16;
    while offset < payload.len() {
        let chunk = (payload.len() - offset).min(mss);
        let is_last = offset + chunk == payload.len();
        let ip6_plen = (tcp_hdr_len + chunk) as u16;

        seg_buf.clear();
        seg_buf.reserve(hdr_len + chunk);
        seg_buf.extend_from_slice(&frame[..hdr_len]);
        seg_buf.extend_from_slice(&payload[offset..offset + chunk]);

        seg_buf[18..20].copy_from_slice(&ip6_plen.to_be_bytes());
        let seq = base_seq.wrapping_add(offset as u32);
        seg_buf[tcp_off + 4..tcp_off + 8].copy_from_slice(&seq.to_be_bytes());

        let mut seg_flags = orig_flags;
        if !is_last {
            seg_flags &= !(0x01 | 0x08);
        }
        if seg_idx > 0 {
            seg_flags &= !0x80;
        }
        seg_buf[tcp_off + 13] = seg_flags;

        emit(seg_buf.as_slice());
        offset += chunk;
        seg_idx = seg_idx.wrapping_add(1);
    }
    Ok(expected_segments)
}
