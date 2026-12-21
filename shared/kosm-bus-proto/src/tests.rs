// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Unit tests for Kosm-Bus geometry validation, BAR 0/BAR 4 layouts, Dekker
//! wake and IRQ coalescing state machines, Admin seqlock, and service helpers.

use core::mem::size_of;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::*;

fn sample_geometry() -> RingGeometry {
    RingGeometry {
        magic: KOSM_BUS_RING_MAGIC,
        version: KOSM_BUS_RING_VERSION,
        service_id: KOSM_BUS_SVC_FS,
        queue_id: 0,
        capacity: 256,
        entry_size: size_of::<KosmDesc>() as u32,
        desc_offset: 512,
        data_offset: 512 + 256 * 32,
        data_size: 65_536,
        flags: KOSM_BUS_RING_F_IRQ_COALESCE | KOSM_BUS_RING_F_GUEST_TO_HOST,
        msix_vector: KOSM_BUS_MSIX_FS_BASE as u32,
        doorbell_offset: doorbell_offset(KOSM_BUS_SVC_FS, 0).unwrap(),
        region_size: 512 + 256 * 32 + 65_536,
    }
}

#[test]
fn slice_range_bounds() {
    assert_eq!(validate_slice_range(0, 0, 0), Some(0..0));
    assert_eq!(validate_slice_range(0, 16, 16), Some(0..16));
    assert_eq!(validate_slice_range(16, 0, 16), Some(16..16));
    assert_eq!(validate_slice_range(12, 4, 16), Some(12..16));
    assert_eq!(validate_slice_range(12, 5, 16), None);
    assert_eq!(validate_slice_range(17, 0, 16), None);
    assert_eq!(validate_slice_range(u32::MAX, 1, u32::MAX as usize), None);
    assert_eq!(validate_slice_range(u32::MAX, u32::MAX, KOSM_BUS_BAR4_DEFAULT_SIZE as usize), None);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(validate_slice_range(0xffff_f000, 0x1000, 0x1_0000_0000), Some(0xffff_f000..0x1_0000_0000));
}

#[test]
fn bar0_offset_helpers() {
    assert_eq!(svc_dir_offset(0), Some(0x1000));
    assert_eq!(svc_dir_offset(15), Some(0x13c0));
    assert_eq!(svc_dir_offset(16), None);

    assert_eq!(doorbell_page_offset(0), Some(0x04000));
    assert_eq!(doorbell_page_offset(15), Some(0x40000));
    assert_eq!(doorbell_page_offset(16), None);

    assert_eq!(doorbell_offset(0, 0), Some(0x04000));
    assert_eq!(doorbell_offset(0, 255), Some(0x04000 + 255 * 64));
    assert_eq!(doorbell_offset(15, 255), Some(0x43fc0));
    assert_eq!(doorbell_offset(0, 256), None);
    assert_eq!(doorbell_offset(16, 0), None);
}

#[test]
fn ring_geometry_validation_and_publish() {
    let g = sample_geometry();
    assert_eq!(g.validate(), Ok(()));
    assert_eq!(g.validate_standard_desc(), Ok(()));
    assert_eq!(g.validate_in_slice(g.region_size), Ok(()));
    assert_eq!(g.validate_in_slice(g.region_size - 1), Err(RingGeometryError::DescArrayOutOfBounds));
    assert_eq!(g.desc_byte_offset(0), 512);
    assert_eq!(g.desc_byte_offset(256), 512);
    assert_eq!(g.desc_byte_offset(257), 544);

    let hdr = KosmRingHdr::new_zeroed();
    hdr.publish_geometry(&g);
    assert_eq!(hdr.snapshot_geometry(), g);

    // Negative cases
    let mut bad = g;
    bad.magic = 0;
    assert_eq!(bad.validate(), Err(RingGeometryError::BadMagic));

    bad = g;
    bad.version = 2;
    assert_eq!(bad.validate(), Err(RingGeometryError::UnsupportedVersion));

    bad = g;
    bad.service_id = KOSM_BUS_MAX_SERVICES;
    assert_eq!(bad.validate(), Err(RingGeometryError::ServiceIdOutOfRange));

    bad = g;
    bad.queue_id = KOSM_BUS_MAX_QUEUES_PER_SVC;
    assert_eq!(bad.validate(), Err(RingGeometryError::QueueIdOutOfRange));

    bad = g;
    bad.capacity = 3;
    assert_eq!(bad.validate(), Err(RingGeometryError::InvalidCapacity));

    bad = g;
    bad.entry_size = 12;
    assert_eq!(bad.validate(), Err(RingGeometryError::InvalidEntrySize));

    bad = g;
    bad.entry_size = 16; // valid custom entry (e.g. Input RingEvent), invalid for standard KosmDesc
    assert_eq!(bad.validate(), Ok(()));
    assert_eq!(bad.validate_standard_desc(), Err(RingGeometryError::InvalidEntrySize));

    bad = g;
    bad.desc_offset = 256;
    assert_eq!(bad.validate(), Err(RingGeometryError::InvalidDescOffset));

    bad = g;
    bad.data_offset = 512 + 256 * 32 - 64;
    assert_eq!(bad.validate(), Err(RingGeometryError::DescDataOverlap));

    bad = g;
    bad.msix_vector = KOSM_BUS_MSIX_VECTORS_MAX;
    assert_eq!(bad.validate(), Err(RingGeometryError::MsixVectorOutOfRange));
}

#[test]
fn bar4_layout_validation() {
    assert_eq!(validate_bar4_layout(&DEFAULT_BAR4_SLICES, KOSM_BUS_BAR4_DEFAULT_SIZE), Ok(()));

    // Exact ghfs_shm calculation matching qemu/mac/virtiofs/wire.h:
    // 16 KiB header + 64 * 1024 inval_paths + 64 * 512 notify_bufs
    // + 32 * (528 * 1024) slots + (128 * 64 * 1024 + 16 KiB) jumbo
    let ghfs_shm_bytes: u64 =
        16 * 1024 + 64 * 1024 + 64 * 512 + 32 * (528 * 1024) + (128 * 64 * 1024 + 16 * 1024);
    assert_eq!(ghfs_shm_bytes, KOSM_BUS_GHFS_SHM_MIN_SIZE);
    assert!(KOSM_BUS_BAR4_FS_SIZE >= ghfs_shm_bytes);

    // Reject unaligned slice
    let bad_align = [Bar4Slice {
        name: "bad",
        service_id: KOSM_BUS_SVC_INPUT,
        offset: 4096,
        size: 16_384,
        isolated_fd: false,
    }];
    assert_eq!(
        validate_bar4_layout(&bad_align, KOSM_BUS_BAR4_DEFAULT_SIZE),
        Err(Bar4LayoutError::SliceNotAligned { index: 0 })
    );

    // Reject overlapping slices
    let overlap = [
        Bar4Slice { name: "a", service_id: KOSM_BUS_SVC_INPUT, offset: 0, size: 32_768, isolated_fd: false },
        Bar4Slice {
            name: "b",
            service_id: KOSM_BUS_SVC_AUDIO,
            offset: 16_384,
            size: 16_384,
            isolated_fd: false,
        },
    ];
    assert_eq!(
        validate_bar4_layout(&overlap, KOSM_BUS_BAR4_DEFAULT_SIZE),
        Err(Bar4LayoutError::SliceOverlap { first: 0, second: 1 })
    );

    // Reject truncated FS slice
    let small_fs = [Bar4Slice {
        name: "fs",
        service_id: KOSM_BUS_SVC_FS,
        offset: 0,
        size: 0x0180_0000, // 24 MiB < 24.625 MiB ghfs_shm
        isolated_fd: false,
    }];
    assert_eq!(
        validate_bar4_layout(&small_fs, KOSM_BUS_BAR4_DEFAULT_SIZE),
        Err(Bar4LayoutError::FsSliceTooSmall { size: 0x0180_0000, min: KOSM_BUS_GHFS_SHM_MIN_SIZE })
    );
}

#[test]
fn dekker_and_irq_state_machine() {
    let sleeping = AtomicU32::new(0);
    assert!(!dekker_should_wake(&sleeping));
    assert!(!dekker_try_wake(&sleeping));

    dekker_mark_sleeping(&sleeping);
    assert!(dekker_should_wake(&sleeping));
    assert!(dekker_try_wake(&sleeping));
    // Second try_wake is coalesced once consumed.
    assert!(!dekker_try_wake(&sleeping));

    dekker_mark_sleeping(&sleeping);
    dekker_clear_sleeping(&sleeping);
    assert!(!dekker_should_wake(&sleeping));

    // 3-state IRQ coalescing
    let irq = AtomicU32::new(KOSM_IRQ_ALWAYS);
    assert!(irq_try_fire(&irq));
    assert!(irq_try_fire(&irq));
    assert_eq!(irq.load(Ordering::Relaxed), KOSM_IRQ_ALWAYS);

    irq_arm(&irq);
    assert_eq!(irq.load(Ordering::Relaxed), KOSM_IRQ_ARMED);
    assert!(irq_try_fire(&irq));
    assert_eq!(irq.load(Ordering::Relaxed), KOSM_IRQ_FIRED);
    // Subsequent raises are coalesced until guest re-arms.
    assert!(!irq_try_fire(&irq));
    assert!(!irq_try_fire(&irq));

    irq_arm(&irq);
    irq_suppress(&irq);
    assert!(!irq_try_fire(&irq));

    irq_set_always(&irq);
    assert!(irq_try_fire(&irq));

    // Untrusted garbage never loops or storms IRQs.
    irq.store(0xdead_beef, Ordering::Relaxed);
    assert!(!irq_try_fire(&irq));
}

#[test]
fn admin_page_clock_seqlock() {
    let admin = KosmAdminPage::new_zeroed();
    assert_eq!(admin.read_clock(4), None);

    let sample = ClockSnapshot {
        vtimer_offset: 0xffff_fffe_1234_5678,
        host_counter: 987_654_321,
        counter_frequency: 24_000_000,
        host_wall_ns: 1_790_000_000_000_000_000,
    };
    admin.write_clock(sample);
    assert_eq!(admin.clock_seq.load(Ordering::Relaxed), 2);
    assert_eq!(admin.read_clock(4), Some(sample));

    // Odd sequence number simulates an in-progress update -> bounded None.
    admin.clock_seq.store(3, Ordering::Relaxed);
    assert_eq!(admin.read_clock(8), None);

    // Host-private seqlock sequence ignores guest tampering in SHM and skips 0 on wrap.
    let mut host_seq = 0u32;
    admin.clock_seq.store(u32::MAX - 1, Ordering::Relaxed);
    admin.write_clock_with_seq(&mut host_seq, sample);
    assert_eq!(host_seq, 2);
    assert_eq!(admin.clock_seq.load(Ordering::Acquire), 2);
    assert_eq!(admin.read_clock(4), Some(sample));

    // Wrap boundary (0xffff_fffe) wraps cleanly to 2 (never 0, which means uninitialized).
    host_seq = u32::MAX - 1;
    admin.write_clock_with_seq(&mut host_seq, sample);
    assert_eq!(host_seq, 2);
    assert_eq!(admin.clock_seq.load(Ordering::Acquire), 2);
    assert_eq!(admin.read_clock(4), Some(sample));
}

#[test]
fn enum_roundtrips() {
    for raw in 0..KOSM_BUS_SVC_COUNT_V1 {
        let svc = ServiceId::from_raw(raw).unwrap();
        assert_eq!(svc.as_u32(), raw);
        assert!(svc.feature_bit().is_power_of_two());
    }
    assert_eq!(ServiceId::from_raw(KOSM_BUS_SVC_COUNT_V1), None);
    assert_eq!(IrqState::from_raw(KOSM_IRQ_ALWAYS), Some(IrqState::Always));
    assert_eq!(IrqState::from_raw(KOSM_IRQ_ARMED), Some(IrqState::Armed));
    assert_eq!(IrqState::from_raw(KOSM_IRQ_FIRED), Some(IrqState::Fired));
    assert_eq!(IrqState::from_raw(3), None);
    assert_eq!(SvcCmd::from_raw(KOSM_BUS_SVC_CMD_BIND_RING), Some(SvcCmd::BindRing));
    assert_eq!(SvcStatus::from_raw(KOSM_BUS_SVC_STATUS_OK), Some(SvcStatus::Ok));
    assert_eq!(SvcState::from_raw(KOSM_BUS_SVC_STATE_ACTIVE), Some(SvcState::Active));
    assert_eq!(HostState::from_raw(KOSM_BUS_HOST_READY), Some(HostState::Ready));
    assert_eq!(PressureLevel::from_raw(KOSM_BUS_PRESSURE_CRITICAL), Some(PressureLevel::Critical));
}

#[test]
fn fs_net_audio_ring_geometries_and_helpers() {
    // FS slot/ring offset helpers & RingGeometry validation
    assert_eq!(fs_slot_offset(0), Some(KOSM_FS_GHFS_SLOTS_OFF));
    assert_eq!(fs_slot_offset(31), Some(KOSM_FS_GHFS_SLOTS_OFF + 31 * KOSM_FS_SLOT_BYTES));
    assert_eq!(fs_slot_offset(32), None);
    assert_eq!(fs_inval_path_offset(0), Some(KOSM_FS_GHFS_INVAL_PATHS_OFF));
    assert_eq!(fs_inval_path_offset(64), None);
    assert_eq!(fs_notify_buf_offset(0), Some(KOSM_FS_GHFS_NOTIFY_BUFS_OFF));
    assert_eq!(fs_notify_buf_offset(64), None);

    let fs_ctrl = KosmFsCtrlHeader::new_zeroed();
    fs_ctrl.set_tag(b"guesthouse");
    assert_eq!(&fs_ctrl.tag_bytes()[..11], b"guesthouse\0");

    for (ring_off, queue_id, msix, dir_flag) in [
        (KOSM_FS_REQ_RING_OFF, KOSM_FS_QUEUE_REQ, KOSM_BUS_MSIX_NONE, KOSM_BUS_RING_F_GUEST_TO_HOST),
        (
            KOSM_FS_REP_RING_OFF,
            KOSM_FS_QUEUE_REQ,
            u32::from(KOSM_BUS_MSIX_FS_REP),
            KOSM_BUS_RING_F_HOST_TO_GUEST,
        ),
        (
            KOSM_FS_NOTIFY_RING_OFF,
            KOSM_FS_QUEUE_NOTIFY,
            u32::from(KOSM_BUS_MSIX_FS_NOTIFY),
            KOSM_BUS_RING_F_HOST_TO_GUEST,
        ),
    ] {
        let geom = RingGeometry {
            magic: KOSM_BUS_RING_MAGIC,
            version: KOSM_BUS_RING_VERSION,
            service_id: KOSM_BUS_SVC_FS,
            queue_id,
            capacity: KOSM_FS_RING_CAPACITY,
            entry_size: size_of::<KosmFsReqDesc>() as u32,
            desc_offset: KOSM_FS_RING_DESC_OFF,
            data_offset: 0,
            data_size: 0,
            flags: KOSM_BUS_RING_F_IRQ_COALESCE | dir_flag,
            msix_vector: msix,
            doorbell_offset: doorbell_offset(KOSM_BUS_SVC_FS, queue_id).unwrap(),
            region_size: u64::from(KOSM_FS_RING_REGION_SIZE),
        };
        assert_eq!(geom.validate_in_slice(KOSM_BUS_BAR4_FS_SIZE), Ok(()));
        assert!(u64::from(ring_off) + geom.region_size <= KOSM_BUS_BAR4_FS_SIZE);
    }

    // Net queue/ring/arena layout validation for 1..=4 queue pairs
    let net_hdr = KosmNetHeader::new_zeroed();
    net_hdr.set_mac([0x52, 0x54, 0x00, 0xaa, 0xbb, 0xcc]);
    assert_eq!(net_hdr.mac_bytes(), [0x52, 0x54, 0x00, 0xaa, 0xbb, 0xcc]);
    assert_eq!(KOSM_NET_DEFAULT_GUEST_IPV4, 0x0a00_020f);
    assert_eq!(KOSM_NET_DEFAULT_GW_IPV4, 0x0a00_0202);
    assert_eq!(KOSM_NET_DEFAULT_DNS_IPV4, 0x0a00_0203);
    assert_eq!(KOSM_NET_DEFAULT_MASK_IPV4, 0xffff_ff00);

    for nq in 1u16..=4 {
        let arena_sz = net_arena_size_for_queues(nq).unwrap();
        assert!(arena_sz.is_multiple_of(KOSM_BUS_PAGE_SIZE));
        assert!(arena_sz.is_multiple_of(KOSM_NET_ARENA_ALIGN));
        assert_eq!(u64::from(arena_sz) * u64::from(nq) * 2, u64::from(KOSM_NET_ARENAS_TOTAL_SIZE));
        for q in 0..u32::from(nq) {
            let tx_q = net_tx_queue(q).unwrap();
            let rx_q = net_rx_queue(q).unwrap();
            let tx_off = net_tx_ring_offset(q).unwrap();
            let rx_off = net_rx_ring_offset(q).unwrap();
            assert!(tx_off + KOSM_NET_RING_REGION_SIZE <= rx_off);
            assert!(rx_off + KOSM_NET_RING_REGION_SIZE <= KOSM_NET_ARENAS_BASE_OFF);

            let tx_geom = RingGeometry {
                magic: KOSM_BUS_RING_MAGIC,
                version: KOSM_BUS_RING_VERSION,
                service_id: KOSM_BUS_SVC_NET,
                queue_id: tx_q,
                capacity: u32::from(KOSM_NET_RING_ENTRIES),
                entry_size: size_of::<KosmNetDesc>() as u32,
                desc_offset: KOSM_NET_RING_DESC_OFF,
                data_offset: 0,
                data_size: 0,
                flags: KOSM_BUS_RING_F_IRQ_COALESCE | KOSM_BUS_RING_F_GUEST_TO_HOST,
                msix_vector: u32::from(KOSM_BUS_MSIX_NET_TX_BASE) + q,
                doorbell_offset: doorbell_offset(KOSM_BUS_SVC_NET, tx_q).unwrap(),
                region_size: u64::from(KOSM_NET_RING_REGION_SIZE),
            };
            assert_eq!(tx_geom.validate_in_slice(KOSM_BUS_BAR4_NET_SIZE), Ok(()));

            let rx_geom = RingGeometry {
                queue_id: rx_q,
                flags: KOSM_BUS_RING_F_IRQ_COALESCE | KOSM_BUS_RING_F_HOST_TO_GUEST,
                msix_vector: u32::from(KOSM_BUS_MSIX_NET_RX_BASE) + q,
                doorbell_offset: doorbell_offset(KOSM_BUS_SVC_NET, rx_q).unwrap(),
                ..tx_geom
            };
            assert_eq!(rx_geom.validate_in_slice(KOSM_BUS_BAR4_NET_SIZE), Ok(()));
        }
    }
    assert_eq!(net_arena_size_for_queues(0), None);
    assert_eq!(net_arena_size_for_queues(5), None);
    assert_eq!(net_tx_queue(4), None);
    assert_eq!(net_rx_queue(4), None);

    // Audio byte-stream ring geometry validation (playback + capture)
    for (ring_off, cap, region_sz, queue_id, msix, dir_flag) in [
        (
            KOSM_AUDIO_PLAYBACK_RING_OFF,
            KOSM_AUDIO_PLAYBACK_RING_CAP,
            KOSM_AUDIO_PLAYBACK_REGION_SIZE,
            KOSM_AUDIO_QUEUE_PLAYBACK,
            u32::from(KOSM_BUS_MSIX_AUDIO_PLAYBACK),
            KOSM_BUS_RING_F_GUEST_TO_HOST,
        ),
        (
            KOSM_AUDIO_CAPTURE_RING_OFF,
            KOSM_AUDIO_CAPTURE_RING_CAP,
            KOSM_AUDIO_CAPTURE_REGION_SIZE,
            KOSM_AUDIO_QUEUE_CAPTURE,
            u32::from(KOSM_BUS_MSIX_AUDIO_CAPTURE),
            KOSM_BUS_RING_F_HOST_TO_GUEST,
        ),
    ] {
        let geom = RingGeometry {
            magic: KOSM_BUS_RING_MAGIC,
            version: KOSM_BUS_RING_VERSION,
            service_id: KOSM_BUS_SVC_AUDIO,
            queue_id,
            capacity: cap,
            entry_size: KOSM_STREAM_RING_ENTRY_SIZE,
            desc_offset: 0,
            data_offset: KOSM_AUDIO_RING_DATA_OFF,
            data_size: cap,
            flags: KOSM_BUS_RING_F_IRQ_COALESCE | dir_flag,
            msix_vector: msix,
            doorbell_offset: doorbell_offset(KOSM_BUS_SVC_AUDIO, queue_id).unwrap(),
            region_size: u64::from(region_sz),
        };
        assert_eq!(geom.validate_byte_stream_in_slice(KOSM_BUS_BAR4_AUDIO_SIZE), Ok(()));
        assert!(u64::from(ring_off) + geom.region_size <= KOSM_BUS_BAR4_AUDIO_SIZE);
    }
}

#[test]
fn stream_channel_layouts_and_svc_state_helpers() {
    for (idx, layout) in STREAM_CHANNEL_LAYOUTS.iter().enumerate() {
        assert_eq!(layout.channel_id, idx as u32);
        assert_eq!(stream_tx_queue(layout.channel_id), Some(layout.tx_queue));
        assert_eq!(stream_rx_queue(layout.channel_id), Some(layout.rx_queue));
        assert_eq!(layout.msix_vector, KOSM_BUS_MSIX_STREAM_BASE + idx as u16);

        let slice_size =
            if layout.isolated_vdec_slice { KOSM_BUS_BAR4_VDEC_SIZE } else { KOSM_BUS_BAR4_STREAM_SIZE };
        let tx_geom = RingGeometry {
            magic: KOSM_BUS_RING_MAGIC,
            version: KOSM_BUS_RING_VERSION,
            service_id: KOSM_BUS_SVC_STREAM,
            queue_id: layout.tx_queue,
            capacity: layout.tx_data_size,
            entry_size: KOSM_STREAM_RING_ENTRY_SIZE,
            desc_offset: 0,
            data_offset: KOSM_STREAM_RING_DATA_OFFSET,
            data_size: layout.tx_data_size,
            flags: KOSM_BUS_RING_F_IRQ_COALESCE | KOSM_BUS_RING_F_GUEST_TO_HOST,
            msix_vector: layout.msix_vector as u32,
            doorbell_offset: doorbell_offset(KOSM_BUS_SVC_STREAM, layout.tx_queue).unwrap(),
            region_size: layout.tx_region_size as u64,
        };
        assert_eq!(tx_geom.validate_byte_stream_in_slice(slice_size), Ok(()));
        assert!(layout.tx_offset as u64 + layout.tx_region_size as u64 <= slice_size);

        let rx_geom = RingGeometry {
            queue_id: layout.rx_queue,
            capacity: layout.rx_data_size,
            data_size: layout.rx_data_size,
            flags: KOSM_BUS_RING_F_IRQ_COALESCE | KOSM_BUS_RING_F_HOST_TO_GUEST,
            doorbell_offset: doorbell_offset(KOSM_BUS_SVC_STREAM, layout.rx_queue).unwrap(),
            region_size: layout.rx_region_size as u64,
            ..tx_geom
        };
        assert_eq!(rx_geom.validate_byte_stream_in_slice(slice_size), Ok(()));
        assert!(layout.rx_offset as u64 + layout.rx_region_size as u64 <= slice_size);
    }
    assert_eq!(stream_tx_queue(KOSM_STREAM_CH_COUNT), None);
    assert_eq!(stream_rx_queue(KOSM_STREAM_CH_COUNT), None);

    let hdr = KosmRingHdr::new_zeroed();
    hdr.svc_state_store_u32(KOSM_STREAM_STATE_HOST_CONN_OFF, 1, Ordering::Release);
    hdr.svc_state_store_u32(KOSM_STREAM_STATE_GUEST_CONN_OFF, 1, Ordering::Release);
    hdr.svc_state_store_u32(KOSM_STREAM_STATE_DIRECT_SHM_OFF, 1, Ordering::Release);
    assert_eq!(hdr.svc_state_load_u32(KOSM_STREAM_STATE_HOST_CONN_OFF, Ordering::Acquire), 1);
    assert_eq!(hdr.svc_state_load_u32(KOSM_STREAM_STATE_GUEST_CONN_OFF, Ordering::Acquire), 1);
    assert_eq!(hdr.svc_state_load_u32(KOSM_STREAM_STATE_DIRECT_SHM_OFF, Ordering::Acquire), 1);
}
