// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Service 2 (Input) and Service 4 (Stream) BAR 4 slice layouts, constants,
//! wire structures, and compile-time invariants.

use core::mem::{align_of, offset_of, size_of};

use crate::constants::*;
use crate::types::KosmRingHdr;

// ---------------------------------------------------------------------------
// Service 2 (Input) BAR 4 Slice Sub-Layout
// ---------------------------------------------------------------------------

pub const KOSM_INPUT_SHM_FILE: &str = "kosm-input.shm";
pub const KOSM_INPUT_WAKE_FILE: &str = "kosm-input.wake";

pub const KOSM_INPUT_SLICE_HDR_OFFSET: u32 = 0;
pub const KOSM_INPUT_SLICE_DESC_OFFSET: u32 = 0x1000; // 4096
pub const KOSM_INPUT_SLICE_CAPACITY: u32 = 2048;
pub const KOSM_INPUT_SLICE_ENTRY_SIZE: u32 = 16;

/// `u32` byte offset of active pointer target inside `KosmRingHdr::svc_state`.
pub const KOSM_INPUT_SVC_STATE_ACTIVE_PTR_OFF: usize = 0;
/// `u32` byte offset of input capability mask inside `KosmRingHdr::svc_state`.
pub const KOSM_INPUT_SVC_STATE_CAPS_OFF: usize = 4;

pub const KOSM_INPUT_CAP_MOUSE: u32 = 1 << 0;
pub const KOSM_INPUT_CAP_TABLET: u32 = 1 << 1;
pub const KOSM_INPUT_CAP_KBD: u32 = 1 << 2;
pub const KOSM_INPUT_CAP_VIRTIO: u32 = 1 << 3;

/// Fixed 16-byte binary input event stored in the Input BAR 4 slice, matching
/// `mac/host/src/input_ring.rs::RingEvent` and `struct kosm_input_event` byte-for-byte.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KosmInputEvent {
    pub kind: u8,
    pub flags: u8,
    pub pad: u16,
    pub code: u32,
    pub value: i32,
    pub seq_or_ts: u32,
}

// ---------------------------------------------------------------------------
// Service 4 (Stream) Channel IDs, Doorbell Queues, and BAR 4 Sub-Layout
// ---------------------------------------------------------------------------

pub const KOSM_STREAM_SHM_FILE: &str = "kosm-stream.shm";
pub const KOSM_STREAM_WAKE_FILE: &str = "kosm-stream.wake";
pub const KOSM_DROP_SPACE_WAKE_FILE: &str = "kosm-drop-space.wake";

pub const KOSM_STREAM_AGENT_SOCK: &str = "agent.sock";
pub const KOSM_STREAM_CLIP_SOCK: &str = "clip.sock";
pub const KOSM_STREAM_VDEC_SOCK: &str = "vdec.sock";
pub const KOSM_STREAM_APPS_SOCK: &str = "apps.sock";

pub const KOSM_STREAM_CH_AGENT: u32 = 0;
pub const KOSM_STREAM_CH_CLIPBOARD: u32 = 1;
pub const KOSM_STREAM_CH_DROP: u32 = 2;
pub const KOSM_STREAM_CH_VDEC: u32 = 3;
pub const KOSM_STREAM_CH_APPS: u32 = 4;
pub const KOSM_STREAM_CH_COUNT: u32 = 5;
pub const KOSM_STREAM_NUM_QUEUES: u32 = KOSM_STREAM_CH_COUNT * 2;

/// Offset of the power-of-two byte buffer inside each stream ring region (16 KiB).
pub const KOSM_STREAM_RING_DATA_OFFSET: u32 = KOSM_BUS_PAGE_SIZE;
/// Byte-stream ring entry size (1 byte per ring index step).
pub const KOSM_STREAM_RING_ENTRY_SIZE: u32 = 1;

/// Returns the Doorbell Page 4 TX queue index (`ch * 2`) for stream channel `ch`.
#[must_use]
pub const fn stream_tx_queue(ch: u32) -> Option<u32> {
    if ch >= KOSM_STREAM_CH_COUNT {
        return None;
    }
    Some(ch * 2)
}

/// Returns the Doorbell Page 4 RX queue index (`ch * 2 + 1`) for stream channel `ch`.
#[must_use]
pub const fn stream_rx_queue(ch: u32) -> Option<u32> {
    if ch >= KOSM_STREAM_CH_COUNT {
        return None;
    }
    Some(ch * 2 + 1)
}

// Isolated vdec_shm_fd (4 MiB at BAR4 + 0x01a1_0000): Ch 3 (VDEC, MSI-X 13)
pub const KOSM_STREAM_VDEC_TX_OFFSET: u32 = 0x00_0000;
pub const KOSM_STREAM_VDEC_TX_DATA_SIZE: u32 = 0x20_0000; // 2 MiB
pub const KOSM_STREAM_VDEC_TX_REGION_SIZE: u32 = 0x20_4000;
pub const KOSM_STREAM_VDEC_RX_OFFSET: u32 = 0x20_4000;
pub const KOSM_STREAM_VDEC_RX_DATA_SIZE: u32 = 0x10_0000; // 1 MiB
pub const KOSM_STREAM_VDEC_RX_REGION_SIZE: u32 = 0x10_4000;
pub const KOSM_STREAM_VDEC_USED_SIZE: u32 = 0x30_8000;

// Shared stream_shm_fd (12 MiB at BAR4 + 0x01e1_0000): Ch 0, 1, 2, 4
pub const KOSM_STREAM_AGENT_TX_OFFSET: u32 = 0x00_0000;
pub const KOSM_STREAM_AGENT_TX_DATA_SIZE: u32 = 0x08_0000; // 512 KiB
pub const KOSM_STREAM_AGENT_TX_REGION_SIZE: u32 = 0x08_4000;
pub const KOSM_STREAM_AGENT_RX_OFFSET: u32 = 0x08_4000;
pub const KOSM_STREAM_AGENT_RX_DATA_SIZE: u32 = 0x08_0000; // 512 KiB
pub const KOSM_STREAM_AGENT_RX_REGION_SIZE: u32 = 0x08_4000;

pub const KOSM_STREAM_CLIPBOARD_TX_OFFSET: u32 = 0x10_8000;
pub const KOSM_STREAM_CLIPBOARD_TX_DATA_SIZE: u32 = 0x10_0000; // 1 MiB
pub const KOSM_STREAM_CLIPBOARD_TX_REGION_SIZE: u32 = 0x10_4000;
pub const KOSM_STREAM_CLIPBOARD_RX_OFFSET: u32 = 0x20_c000;
pub const KOSM_STREAM_CLIPBOARD_RX_DATA_SIZE: u32 = 0x10_0000; // 1 MiB
pub const KOSM_STREAM_CLIPBOARD_RX_REGION_SIZE: u32 = 0x10_4000;

pub const KOSM_STREAM_DROP_TX_OFFSET: u32 = 0x31_0000;
pub const KOSM_STREAM_DROP_TX_DATA_SIZE: u32 = 0x04_0000; // 256 KiB
pub const KOSM_STREAM_DROP_TX_REGION_SIZE: u32 = 0x04_4000;
pub const KOSM_STREAM_DROP_RX_OFFSET: u32 = 0x35_4000;
pub const KOSM_STREAM_DROP_RX_DATA_SIZE: u32 = 0x40_0000; // 4 MiB
pub const KOSM_STREAM_DROP_RX_REGION_SIZE: u32 = 0x40_4000;

pub const KOSM_STREAM_APPS_TX_OFFSET: u32 = 0x75_8000;
pub const KOSM_STREAM_APPS_TX_DATA_SIZE: u32 = 0x08_0000; // 512 KiB
pub const KOSM_STREAM_APPS_TX_REGION_SIZE: u32 = 0x08_4000;
pub const KOSM_STREAM_APPS_RX_OFFSET: u32 = 0x7d_c000;
pub const KOSM_STREAM_APPS_RX_DATA_SIZE: u32 = 0x08_0000; // 512 KiB
pub const KOSM_STREAM_APPS_RX_REGION_SIZE: u32 = 0x08_4000;

pub const KOSM_STREAM_SHM_USED_SIZE: u32 = 0x86_0000;

/// Offsets of `u32` connection/mode flags inside stream `KosmRingHdr::svc_state`.
pub const KOSM_STREAM_STATE_HOST_CONN_OFF: usize = 0;
pub const KOSM_STREAM_STATE_GUEST_CONN_OFF: usize = 4;
pub const KOSM_STREAM_STATE_DIRECT_SHM_OFF: usize = 8;

/// VDEC `SCM_RIGHTS` SHM upgrade greeting magic (`"VSHM"`).
pub const KOSM_VDEC_SHM_MAGIC: u32 = 0x4d48_5356;
pub const KOSM_VDEC_SHM_VERSION: u32 = 1;
pub const KOSM_VDEC_SHM_NUM_FDS: usize = 3;

/// 16-byte greeting sent on `<run_dir>/vdec.sock` accompanied by 3 `SCM_RIGHTS` FDs:
/// `[0] = vdec_shm_fd`, `[1] = kick_rx_fd`, `[2] = irq_tx_fd`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KosmVdecShmHello {
    pub magic: u32,
    pub version: u32,
    pub slice_size: u64,
}

/// Static geometry description of one Service 4 stream channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamChannelLayout {
    pub channel_id: u32,
    pub name: &'static str,
    pub msix_vector: u16,
    pub tx_queue: u32,
    pub rx_queue: u32,
    pub isolated_vdec_slice: bool,
    pub tx_offset: u32,
    pub tx_data_size: u32,
    pub tx_region_size: u32,
    pub rx_offset: u32,
    pub rx_data_size: u32,
    pub rx_region_size: u32,
}

/// Canonical geometry table for all 5 Service 4 stream channels (`0..5`).
pub const STREAM_CHANNEL_LAYOUTS: [StreamChannelLayout; KOSM_STREAM_CH_COUNT as usize] = [
    StreamChannelLayout {
        channel_id: KOSM_STREAM_CH_AGENT,
        name: "agent",
        msix_vector: KOSM_BUS_MSIX_STREAM_AGENT,
        tx_queue: KOSM_STREAM_CH_AGENT * 2,
        rx_queue: KOSM_STREAM_CH_AGENT * 2 + 1,
        isolated_vdec_slice: false,
        tx_offset: KOSM_STREAM_AGENT_TX_OFFSET,
        tx_data_size: KOSM_STREAM_AGENT_TX_DATA_SIZE,
        tx_region_size: KOSM_STREAM_AGENT_TX_REGION_SIZE,
        rx_offset: KOSM_STREAM_AGENT_RX_OFFSET,
        rx_data_size: KOSM_STREAM_AGENT_RX_DATA_SIZE,
        rx_region_size: KOSM_STREAM_AGENT_RX_REGION_SIZE,
    },
    StreamChannelLayout {
        channel_id: KOSM_STREAM_CH_CLIPBOARD,
        name: "clipboard",
        msix_vector: KOSM_BUS_MSIX_STREAM_CLIPBOARD,
        tx_queue: KOSM_STREAM_CH_CLIPBOARD * 2,
        rx_queue: KOSM_STREAM_CH_CLIPBOARD * 2 + 1,
        isolated_vdec_slice: false,
        tx_offset: KOSM_STREAM_CLIPBOARD_TX_OFFSET,
        tx_data_size: KOSM_STREAM_CLIPBOARD_TX_DATA_SIZE,
        tx_region_size: KOSM_STREAM_CLIPBOARD_TX_REGION_SIZE,
        rx_offset: KOSM_STREAM_CLIPBOARD_RX_OFFSET,
        rx_data_size: KOSM_STREAM_CLIPBOARD_RX_DATA_SIZE,
        rx_region_size: KOSM_STREAM_CLIPBOARD_RX_REGION_SIZE,
    },
    StreamChannelLayout {
        channel_id: KOSM_STREAM_CH_DROP,
        name: "drop",
        msix_vector: KOSM_BUS_MSIX_STREAM_DROP,
        tx_queue: KOSM_STREAM_CH_DROP * 2,
        rx_queue: KOSM_STREAM_CH_DROP * 2 + 1,
        isolated_vdec_slice: false,
        tx_offset: KOSM_STREAM_DROP_TX_OFFSET,
        tx_data_size: KOSM_STREAM_DROP_TX_DATA_SIZE,
        tx_region_size: KOSM_STREAM_DROP_TX_REGION_SIZE,
        rx_offset: KOSM_STREAM_DROP_RX_OFFSET,
        rx_data_size: KOSM_STREAM_DROP_RX_DATA_SIZE,
        rx_region_size: KOSM_STREAM_DROP_RX_REGION_SIZE,
    },
    StreamChannelLayout {
        channel_id: KOSM_STREAM_CH_VDEC,
        name: "vdec",
        msix_vector: KOSM_BUS_MSIX_STREAM_VDEC,
        tx_queue: KOSM_STREAM_CH_VDEC * 2,
        rx_queue: KOSM_STREAM_CH_VDEC * 2 + 1,
        isolated_vdec_slice: true,
        tx_offset: KOSM_STREAM_VDEC_TX_OFFSET,
        tx_data_size: KOSM_STREAM_VDEC_TX_DATA_SIZE,
        tx_region_size: KOSM_STREAM_VDEC_TX_REGION_SIZE,
        rx_offset: KOSM_STREAM_VDEC_RX_OFFSET,
        rx_data_size: KOSM_STREAM_VDEC_RX_DATA_SIZE,
        rx_region_size: KOSM_STREAM_VDEC_RX_REGION_SIZE,
    },
    StreamChannelLayout {
        channel_id: KOSM_STREAM_CH_APPS,
        name: "apps",
        msix_vector: KOSM_BUS_MSIX_STREAM_APPS,
        tx_queue: KOSM_STREAM_CH_APPS * 2,
        rx_queue: KOSM_STREAM_CH_APPS * 2 + 1,
        isolated_vdec_slice: false,
        tx_offset: KOSM_STREAM_APPS_TX_OFFSET,
        tx_data_size: KOSM_STREAM_APPS_TX_DATA_SIZE,
        tx_region_size: KOSM_STREAM_APPS_TX_REGION_SIZE,
        rx_offset: KOSM_STREAM_APPS_RX_OFFSET,
        rx_data_size: KOSM_STREAM_APPS_RX_DATA_SIZE,
        rx_region_size: KOSM_STREAM_APPS_RX_REGION_SIZE,
    },
];

// ---------------------------------------------------------------------------
// Compile-Time Input & Stream ABI Assertions
// ---------------------------------------------------------------------------

const _: () = {
    // Input slice sub-layout invariants
    assert!(size_of::<KosmInputEvent>() == KOSM_INPUT_SLICE_ENTRY_SIZE as usize);
    assert!(align_of::<KosmInputEvent>() == 4);
    assert!(offset_of!(KosmInputEvent, kind) == 0);
    assert!(offset_of!(KosmInputEvent, flags) == 1);
    assert!(offset_of!(KosmInputEvent, pad) == 2);
    assert!(offset_of!(KosmInputEvent, code) == 4);
    assert!(offset_of!(KosmInputEvent, value) == 8);
    assert!(offset_of!(KosmInputEvent, seq_or_ts) == 12);
    assert!(KOSM_INPUT_SLICE_HDR_OFFSET == 0);
    assert!(KOSM_INPUT_SLICE_DESC_OFFSET as usize >= size_of::<KosmRingHdr>());
    assert!(KOSM_INPUT_SLICE_CAPACITY.is_power_of_two());
    assert!(
        KOSM_INPUT_SLICE_DESC_OFFSET as u64
            + (KOSM_INPUT_SLICE_CAPACITY as u64) * (KOSM_INPUT_SLICE_ENTRY_SIZE as u64)
            <= KOSM_BUS_BAR4_INPUT_SIZE
    );
    assert!(KOSM_INPUT_SVC_STATE_CAPS_OFF + 4 <= 128);

    // Stream VDEC isolated slice (4 MiB) sub-layout invariants
    assert!(KOSM_STREAM_VDEC_TX_OFFSET.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_STREAM_VDEC_TX_REGION_SIZE.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_STREAM_VDEC_TX_DATA_SIZE.is_power_of_two());
    assert!(KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_VDEC_TX_DATA_SIZE == KOSM_STREAM_VDEC_TX_REGION_SIZE);
    assert!(KOSM_STREAM_VDEC_RX_OFFSET.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_STREAM_VDEC_RX_REGION_SIZE.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_STREAM_VDEC_RX_DATA_SIZE.is_power_of_two());
    assert!(KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_VDEC_RX_DATA_SIZE == KOSM_STREAM_VDEC_RX_REGION_SIZE);
    assert!(KOSM_STREAM_VDEC_TX_OFFSET + KOSM_STREAM_VDEC_TX_REGION_SIZE == KOSM_STREAM_VDEC_RX_OFFSET);
    assert!(KOSM_STREAM_VDEC_RX_OFFSET + KOSM_STREAM_VDEC_RX_REGION_SIZE == KOSM_STREAM_VDEC_USED_SIZE);
    assert!(KOSM_STREAM_VDEC_USED_SIZE as u64 <= KOSM_BUS_BAR4_VDEC_SIZE);

    // Stream shared slice (12 MiB) sub-layout invariants
    assert!(KOSM_STREAM_AGENT_TX_OFFSET.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_STREAM_AGENT_TX_DATA_SIZE.is_power_of_two());
    assert!(
        KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_AGENT_TX_DATA_SIZE == KOSM_STREAM_AGENT_TX_REGION_SIZE
    );
    assert!(KOSM_STREAM_AGENT_TX_OFFSET + KOSM_STREAM_AGENT_TX_REGION_SIZE == KOSM_STREAM_AGENT_RX_OFFSET);
    assert!(KOSM_STREAM_AGENT_RX_DATA_SIZE.is_power_of_two());
    assert!(
        KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_AGENT_RX_DATA_SIZE == KOSM_STREAM_AGENT_RX_REGION_SIZE
    );
    assert!(
        KOSM_STREAM_AGENT_RX_OFFSET + KOSM_STREAM_AGENT_RX_REGION_SIZE == KOSM_STREAM_CLIPBOARD_TX_OFFSET
    );

    assert!(KOSM_STREAM_CLIPBOARD_TX_OFFSET.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_STREAM_CLIPBOARD_TX_DATA_SIZE.is_power_of_two());
    assert!(
        KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_CLIPBOARD_TX_DATA_SIZE
            == KOSM_STREAM_CLIPBOARD_TX_REGION_SIZE
    );
    assert!(
        KOSM_STREAM_CLIPBOARD_TX_OFFSET + KOSM_STREAM_CLIPBOARD_TX_REGION_SIZE
            == KOSM_STREAM_CLIPBOARD_RX_OFFSET
    );
    assert!(KOSM_STREAM_CLIPBOARD_RX_DATA_SIZE.is_power_of_two());
    assert!(
        KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_CLIPBOARD_RX_DATA_SIZE
            == KOSM_STREAM_CLIPBOARD_RX_REGION_SIZE
    );
    assert!(
        KOSM_STREAM_CLIPBOARD_RX_OFFSET + KOSM_STREAM_CLIPBOARD_RX_REGION_SIZE == KOSM_STREAM_DROP_TX_OFFSET
    );

    assert!(KOSM_STREAM_DROP_TX_OFFSET.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_STREAM_DROP_TX_DATA_SIZE.is_power_of_two());
    assert!(KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_DROP_TX_DATA_SIZE == KOSM_STREAM_DROP_TX_REGION_SIZE);
    assert!(KOSM_STREAM_DROP_TX_OFFSET + KOSM_STREAM_DROP_TX_REGION_SIZE == KOSM_STREAM_DROP_RX_OFFSET);
    assert!(KOSM_STREAM_DROP_RX_DATA_SIZE.is_power_of_two());
    assert!(KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_DROP_RX_DATA_SIZE == KOSM_STREAM_DROP_RX_REGION_SIZE);
    assert!(KOSM_STREAM_DROP_RX_OFFSET + KOSM_STREAM_DROP_RX_REGION_SIZE == KOSM_STREAM_APPS_TX_OFFSET);

    assert!(KOSM_STREAM_APPS_TX_OFFSET.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_STREAM_APPS_TX_DATA_SIZE.is_power_of_two());
    assert!(KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_APPS_TX_DATA_SIZE == KOSM_STREAM_APPS_TX_REGION_SIZE);
    assert!(KOSM_STREAM_APPS_TX_OFFSET + KOSM_STREAM_APPS_TX_REGION_SIZE == KOSM_STREAM_APPS_RX_OFFSET);
    assert!(KOSM_STREAM_APPS_RX_DATA_SIZE.is_power_of_two());
    assert!(KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_APPS_RX_DATA_SIZE == KOSM_STREAM_APPS_RX_REGION_SIZE);
    assert!(KOSM_STREAM_APPS_RX_OFFSET + KOSM_STREAM_APPS_RX_REGION_SIZE == KOSM_STREAM_SHM_USED_SIZE);

    assert!(KOSM_STREAM_SHM_USED_SIZE as u64 <= KOSM_BUS_BAR4_STREAM_SIZE);
    assert!(KOSM_STREAM_STATE_DIRECT_SHM_OFF + 4 <= 128);
    assert!(KOSM_STREAM_NUM_QUEUES <= KOSM_BUS_MAX_QUEUES_PER_SVC);
    assert!(KOSM_STREAM_CH_COUNT <= KOSM_BUS_MSIX_STREAM_COUNT as u32);

    // KosmVdecShmHello (16 B)
    assert!(size_of::<KosmVdecShmHello>() == 16);
    assert!(align_of::<KosmVdecShmHello>() == 8);
    assert!(offset_of!(KosmVdecShmHello, magic) == 0);
    assert!(offset_of!(KosmVdecShmHello, version) == 4);
    assert!(offset_of!(KosmVdecShmHello, slice_size) == 8);
};
