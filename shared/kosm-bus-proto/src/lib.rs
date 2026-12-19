// SPDX-License-Identifier: GPL-2.0-or-later
//! Single-source-of-truth Kosm-Bus v1.0 wire ABI for the Profil B paravirtual
//! PCIe hub (`00:06.1`, PCI `1af4:10f2`, sibling to Kosmodrom GPU `1af4:10f1`
//! at `00:06.0`).
//!
//! All constants, register offsets, BAR layouts, and `#[repr(C)]` structures
//! mirror `include/kosm_bus_proto.h` byte-for-byte.

#![no_std]

#[cfg(test)]
extern crate std;

use core::fmt;
use core::mem::{align_of, offset_of, size_of};
use core::ops::Range;
use core::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering, fence};

// ---------------------------------------------------------------------------
// PCI Identity (Profil B: Hub at 00:06.1, sibling GPU at 00:06.0)
// ---------------------------------------------------------------------------

pub const KOSM_BUS_PCI_VENDOR: u16 = 0x1af4;
pub const KOSM_BUS_PCI_DEVICE: u16 = 0x10f2;
pub const KOSM_BUS_PCI_REV: u8 = 0x01;
/// Subsystem vendor ID (`"RX"`).
pub const KOSM_BUS_PCI_SUBSYS_VENDOR: u16 = 0x5258;
/// Subsystem device ID (`"KB"`).
pub const KOSM_BUS_PCI_SUBSYS_DEVICE: u16 = 0x4b42;
/// PCI class code: Other system peripheral (`08:80:00`).
pub const KOSM_BUS_PCI_CLASS: u32 = 0x088000;

/// Profil B sibling Kosmodrom GPU PCI vendor (`00:06.0`).
pub const KOSM_BUS_GPU_PCI_VENDOR: u16 = 0x1af4;
/// Profil B sibling Kosmodrom GPU PCI device (`00:06.0`).
pub const KOSM_BUS_GPU_PCI_DEVICE: u16 = 0x10f1;

// ---------------------------------------------------------------------------
// Alignment, Geometry, and BAR Numbers
// ---------------------------------------------------------------------------

pub const KOSM_BUS_PAGE_SHIFT: u32 = 14;
/// Apple Silicon host page alignment (16 KiB).
pub const KOSM_BUS_PAGE_SIZE: u32 = 16_384;
/// Apple Silicon cache line size (128 B).
pub const KOSM_BUS_CACHE_LINE: u32 = 128;

pub const KOSM_BUS_MAX_SERVICES: u32 = 16;
pub const KOSM_BUS_MAX_QUEUES_PER_SVC: u32 = 256;
pub const KOSM_BUS_DOORBELL_STRIDE: u32 = 64;

pub const KOSM_BUS_MSIX_VECTORS_DEFAULT: u32 = 32;
pub const KOSM_BUS_MSIX_VECTORS_MAX: u32 = 64;
pub const KOSM_BUS_MSIX_NONE: u32 = 0xffff_ffff;

/// BAR 0: 512 KiB MMIO control, per-service doorbell pages, and MSI-X tables.
pub const KOSM_BUS_BAR_MMIO: u8 = 0;
/// BAR 2: Optional / GPU-unified host-memory window.
pub const KOSM_BUS_BAR_HOSTMEM: u8 = 2;
/// BAR 4: Default 64 MiB 16 KiB-aligned per-service POSIX-SHM slices.
pub const KOSM_BUS_BAR_SHM: u8 = 4;

pub const KOSM_BUS_BAR0_PAGES: u32 = 32;
pub const KOSM_BUS_BAR0_SIZE: u32 = 0x8_0000;
pub const KOSM_BUS_BAR4_DEFAULT_SIZE: u64 = 0x0400_0000;

// ---------------------------------------------------------------------------
// BAR 0 MMIO Register Layout
// ---------------------------------------------------------------------------

/// Magic register value (`"KBUS"`).
pub const KOSM_BUS_MAGIC: u32 = 0x4b42_5553;
pub const KOSM_BUS_PROTO_MAJOR: u32 = 1;
pub const KOSM_BUS_PROTO_MINOR: u32 = 0;
pub const KOSM_BUS_PROTO_VER: u32 = (KOSM_BUS_PROTO_MAJOR << 16) | KOSM_BUS_PROTO_MINOR;

// Page 0 (0x00000..0x03FFF): Global Control & Capability Registers
pub const KOSM_BUS_REG_MAGIC: u32 = 0x000;
pub const KOSM_BUS_REG_PROTO_VER: u32 = 0x004;
pub const KOSM_BUS_REG_DEVICE_STATUS: u32 = 0x008;
pub const KOSM_BUS_REG_NUM_SERVICES: u32 = 0x00c;
pub const KOSM_BUS_REG_FEATURES_LO: u32 = 0x010;
pub const KOSM_BUS_REG_FEATURES_HI: u32 = 0x014;
pub const KOSM_BUS_REG_ACK_FEATURES_LO: u32 = 0x018;
pub const KOSM_BUS_REG_ACK_FEATURES_HI: u32 = 0x01c;
pub const KOSM_BUS_REG_ADMIN_RING_GPA: u32 = 0x020;
pub const KOSM_BUS_REG_ADMIN_RING_GPA_LO: u32 = 0x020;
pub const KOSM_BUS_REG_ADMIN_RING_GPA_HI: u32 = 0x024;
pub const KOSM_BUS_REG_VTIMER_OFFSET: u32 = 0x028;
pub const KOSM_BUS_REG_VTIMER_OFFSET_LO: u32 = 0x028;
pub const KOSM_BUS_REG_VTIMER_OFFSET_HI: u32 = 0x02c;
pub const KOSM_BUS_REG_HOSTMEM_SIZE: u32 = 0x030;
pub const KOSM_BUS_REG_HOSTMEM_SIZE_LO: u32 = 0x030;
pub const KOSM_BUS_REG_HOSTMEM_SIZE_HI: u32 = 0x034;
pub const KOSM_BUS_REG_DISCARD_OFF: u32 = 0x038;
pub const KOSM_BUS_REG_DISCARD_OFF_LO: u32 = 0x038;
pub const KOSM_BUS_REG_DISCARD_OFF_HI: u32 = 0x03c;
pub const KOSM_BUS_REG_DISCARD_LEN: u32 = 0x040;
pub const KOSM_BUS_REG_DISCARD_LEN_LO: u32 = 0x040;
pub const KOSM_BUS_REG_DISCARD_LEN_HI: u32 = 0x044;
pub const KOSM_BUS_REG_SHM_BAR4_SIZE: u32 = 0x048;
pub const KOSM_BUS_REG_SHM_BAR4_SIZE_LO: u32 = 0x048;
pub const KOSM_BUS_REG_SHM_BAR4_SIZE_HI: u32 = 0x04c;
pub const KOSM_BUS_REG_SVC_SELECT: u32 = 0x050;
pub const KOSM_BUS_REG_SVC_CMD: u32 = 0x054;
pub const KOSM_BUS_REG_SVC_ARG0: u32 = 0x058;
pub const KOSM_BUS_REG_SVC_ARG0_LO: u32 = 0x058;
pub const KOSM_BUS_REG_SVC_ARG0_HI: u32 = 0x05c;
pub const KOSM_BUS_REG_SVC_ARG1: u32 = 0x060;
pub const KOSM_BUS_REG_SVC_ARG1_LO: u32 = 0x060;
pub const KOSM_BUS_REG_SVC_ARG1_HI: u32 = 0x064;
pub const KOSM_BUS_REG_SVC_STATUS: u32 = 0x068;

// DEVICE_STATUS bits
pub const KOSM_BUS_STATUS_HOST_READY: u32 = 1 << 0;
pub const KOSM_BUS_STATUS_GUEST_OK: u32 = 1 << 1;
pub const KOSM_BUS_STATUS_RESET_REQ: u32 = 1 << 2;
pub const KOSM_BUS_STATUS_HOST_GONE: u32 = 1 << 3;
pub const KOSM_BUS_STATUS_PAUSED: u32 = 1 << 4;

// SVC_CMD opcodes
pub const KOSM_BUS_SVC_CMD_NONE: u32 = 0;
pub const KOSM_BUS_SVC_CMD_BIND_RING: u32 = 1;
pub const KOSM_BUS_SVC_CMD_RESET_SVC: u32 = 2;
pub const KOSM_BUS_SVC_CMD_ENABLE_SVC: u32 = 3;
pub const KOSM_BUS_SVC_CMD_DISABLE_SVC: u32 = 4;

// SVC_STATUS result codes
pub const KOSM_BUS_SVC_STATUS_OK: u32 = 0;
pub const KOSM_BUS_SVC_STATUS_BUSY: u32 = 1;
pub const KOSM_BUS_SVC_STATUS_EINVAL: u32 = 2;
pub const KOSM_BUS_SVC_STATUS_ENOENT: u32 = 3;
pub const KOSM_BUS_SVC_STATUS_ENOSYS: u32 = 4;
pub const KOSM_BUS_SVC_STATUS_EIO: u32 = 5;

// Page 0: Early-FB Registers (0x100..0x11C, compatible with kosmfb.rom)
pub const KOSM_BUS_REG_FB_BASE: u32 = 0x100;
pub const KOSM_BUS_REG_FB_ENABLE: u32 = 0x100;
pub const KOSM_BUS_REG_FB_MODE_COUNT: u32 = 0x104;
pub const KOSM_BUS_REG_FB_MODE_SELECT: u32 = 0x108;
pub const KOSM_BUS_REG_FB_MODE_SIZE: u32 = 0x10c;
pub const KOSM_BUS_REG_FB_PAGE: u32 = 0x110;
pub const KOSM_BUS_REG_FB_LENGTH: u32 = 0x114;
pub const KOSM_BUS_REG_FB_DEPTH: u32 = 0x118;
pub const KOSM_BUS_REG_FB_MODE: u32 = 0x11c;
pub const KOSM_BUS_REG_FB_END: u32 = 0x120;

pub const KOSM_BUS_FB_ENABLE_OFF: u32 = 0;
pub const KOSM_BUS_FB_ENABLE_ON: u32 = 1;
pub const KOSM_BUS_FB_MODE_NONE: u32 = 0xffff_ffff;

// Page 0: Service Directory (16 x 64 B at 0x1000..0x13FF)
pub const KOSM_BUS_REG_SVC_DIR_BASE: u32 = 0x1000;
pub const KOSM_BUS_REG_SVC_DIR_STRIDE: u32 = 64;
pub const KOSM_BUS_REG_SVC_DIR_END: u32 = 0x1400;

// Pages 1..16: Dedicated 16 KiB per-service doorbell pages
pub const KOSM_BUS_DOORBELL_BASE: u32 = 0x04000;
pub const KOSM_BUS_DOORBELL_END: u32 = 0x44000;

// Pages 17..18: MSI-X Table & PBA
pub const KOSM_BUS_MSIX_TABLE_OFFSET: u32 = 0x44000;
pub const KOSM_BUS_MSIX_PBA_OFFSET: u32 = 0x48000;

/// Returns the BAR 0 byte offset of service `svc_id`'s directory descriptor,
/// or `None` if `svc_id >= KOSM_BUS_MAX_SERVICES`.
#[must_use]
pub const fn svc_dir_offset(svc_id: u32) -> Option<u32> {
    if svc_id >= KOSM_BUS_MAX_SERVICES {
        return None;
    }
    Some(KOSM_BUS_REG_SVC_DIR_BASE + svc_id * KOSM_BUS_REG_SVC_DIR_STRIDE)
}

/// Returns the BAR 0 byte offset of service `svc_id`'s 16 KiB doorbell page,
/// or `None` if `svc_id >= KOSM_BUS_MAX_SERVICES`.
#[must_use]
pub const fn doorbell_page_offset(svc_id: u32) -> Option<u32> {
    if svc_id >= KOSM_BUS_MAX_SERVICES {
        return None;
    }
    Some(KOSM_BUS_DOORBELL_BASE + svc_id * KOSM_BUS_PAGE_SIZE)
}

/// Returns the BAR 0 byte offset of `(svc_id, queue_id)`'s doorbell register,
/// or `None` if either index is out of range.
#[must_use]
pub const fn doorbell_offset(svc_id: u32, queue_id: u32) -> Option<u32> {
    if svc_id >= KOSM_BUS_MAX_SERVICES || queue_id >= KOSM_BUS_MAX_QUEUES_PER_SVC {
        return None;
    }
    Some(KOSM_BUS_DOORBELL_BASE + svc_id * KOSM_BUS_PAGE_SIZE + queue_id * KOSM_BUS_DOORBELL_STRIDE)
}

// ---------------------------------------------------------------------------
// Global Feature Bits (64-bit)
// ---------------------------------------------------------------------------

pub const KOSM_BUS_F_MSIX: u64 = 1 << 0;
pub const KOSM_BUS_F_HOSTMEM_BAR2: u64 = 1 << 1;
pub const KOSM_BUS_F_SHM_BAR4: u64 = 1 << 2;
pub const KOSM_BUS_F_EARLY_FB: u64 = 1 << 3;
pub const KOSM_BUS_F_DIRECT_DOORBELL_PAGES: u64 = 1 << 4;
pub const KOSM_BUS_F_IRQ_COALESCE: u64 = 1 << 5;
pub const KOSM_BUS_F_CLOCK_SYNC: u64 = 1 << 6;
pub const KOSM_BUS_F_HOTPLUG_SVC: u64 = 1 << 7;
pub const KOSM_BUS_F_SVC_GPU: u64 = 1 << 8;
pub const KOSM_BUS_F_SVC_INPUT: u64 = 1 << 9;
pub const KOSM_BUS_F_SVC_FS: u64 = 1 << 10;
pub const KOSM_BUS_F_SVC_STREAM: u64 = 1 << 11;
pub const KOSM_BUS_F_SVC_NET: u64 = 1 << 12;
pub const KOSM_BUS_F_SVC_AUDIO: u64 = 1 << 13;
pub const KOSM_BUS_F_SVC_MEMCTRL: u64 = 1 << 14;
pub const KOSM_BUS_F_SVC_ADMIN: u64 = 1 << 15;

// ---------------------------------------------------------------------------
// Service IDs, Flags, and States
// ---------------------------------------------------------------------------

pub const KOSM_BUS_SVC_ADMIN: u32 = 0;
pub const KOSM_BUS_SVC_GPU: u32 = 1;
pub const KOSM_BUS_SVC_INPUT: u32 = 2;
pub const KOSM_BUS_SVC_FS: u32 = 3;
pub const KOSM_BUS_SVC_STREAM: u32 = 4;
pub const KOSM_BUS_SVC_NET: u32 = 5;
pub const KOSM_BUS_SVC_AUDIO: u32 = 6;
pub const KOSM_BUS_SVC_MEMCTRL: u32 = 7;
pub const KOSM_BUS_SVC_COUNT_V1: u32 = 8;

pub const KOSM_BUS_SVC_F_ENABLED: u32 = 1 << 0;
pub const KOSM_BUS_SVC_F_BAR4_SHM: u32 = 1 << 1;
pub const KOSM_BUS_SVC_F_GUEST_RAM_OK: u32 = 1 << 2;
pub const KOSM_BUS_SVC_F_ISOLATED_FD: u32 = 1 << 3;
pub const KOSM_BUS_SVC_F_RESTARTABLE: u32 = 1 << 4;

pub const KOSM_BUS_SVC_STATE_OFFLINE: u32 = 0;
pub const KOSM_BUS_SVC_STATE_READY: u32 = 1;
pub const KOSM_BUS_SVC_STATE_ACTIVE: u32 = 2;
pub const KOSM_BUS_SVC_STATE_RESETTING: u32 = 3;
pub const KOSM_BUS_SVC_STATE_ERROR: u32 = 4;

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ServiceId {
    Admin = KOSM_BUS_SVC_ADMIN,
    Gpu = KOSM_BUS_SVC_GPU,
    Input = KOSM_BUS_SVC_INPUT,
    Fs = KOSM_BUS_SVC_FS,
    Stream = KOSM_BUS_SVC_STREAM,
    Net = KOSM_BUS_SVC_NET,
    Audio = KOSM_BUS_SVC_AUDIO,
    MemCtrl = KOSM_BUS_SVC_MEMCTRL,
}

impl ServiceId {
    #[must_use]
    pub const fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            KOSM_BUS_SVC_ADMIN => Some(Self::Admin),
            KOSM_BUS_SVC_GPU => Some(Self::Gpu),
            KOSM_BUS_SVC_INPUT => Some(Self::Input),
            KOSM_BUS_SVC_FS => Some(Self::Fs),
            KOSM_BUS_SVC_STREAM => Some(Self::Stream),
            KOSM_BUS_SVC_NET => Some(Self::Net),
            KOSM_BUS_SVC_AUDIO => Some(Self::Audio),
            KOSM_BUS_SVC_MEMCTRL => Some(Self::MemCtrl),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }

    /// Global `FEATURES` bit corresponding to this service.
    #[must_use]
    pub const fn feature_bit(self) -> u64 {
        match self {
            Self::Admin => KOSM_BUS_F_SVC_ADMIN,
            Self::Gpu => KOSM_BUS_F_SVC_GPU,
            Self::Input => KOSM_BUS_F_SVC_INPUT,
            Self::Fs => KOSM_BUS_F_SVC_FS,
            Self::Stream => KOSM_BUS_F_SVC_STREAM,
            Self::Net => KOSM_BUS_F_SVC_NET,
            Self::Audio => KOSM_BUS_F_SVC_AUDIO,
            Self::MemCtrl => KOSM_BUS_F_SVC_MEMCTRL,
        }
    }
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SvcCmd {
    None = KOSM_BUS_SVC_CMD_NONE,
    BindRing = KOSM_BUS_SVC_CMD_BIND_RING,
    ResetSvc = KOSM_BUS_SVC_CMD_RESET_SVC,
    EnableSvc = KOSM_BUS_SVC_CMD_ENABLE_SVC,
    DisableSvc = KOSM_BUS_SVC_CMD_DISABLE_SVC,
}

impl SvcCmd {
    #[must_use]
    pub const fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            KOSM_BUS_SVC_CMD_NONE => Some(Self::None),
            KOSM_BUS_SVC_CMD_BIND_RING => Some(Self::BindRing),
            KOSM_BUS_SVC_CMD_RESET_SVC => Some(Self::ResetSvc),
            KOSM_BUS_SVC_CMD_ENABLE_SVC => Some(Self::EnableSvc),
            KOSM_BUS_SVC_CMD_DISABLE_SVC => Some(Self::DisableSvc),
            _ => None,
        }
    }
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SvcStatus {
    Ok = KOSM_BUS_SVC_STATUS_OK,
    Busy = KOSM_BUS_SVC_STATUS_BUSY,
    Einval = KOSM_BUS_SVC_STATUS_EINVAL,
    Enoent = KOSM_BUS_SVC_STATUS_ENOENT,
    Enosys = KOSM_BUS_SVC_STATUS_ENOSYS,
    Eio = KOSM_BUS_SVC_STATUS_EIO,
}

impl SvcStatus {
    #[must_use]
    pub const fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            KOSM_BUS_SVC_STATUS_OK => Some(Self::Ok),
            KOSM_BUS_SVC_STATUS_BUSY => Some(Self::Busy),
            KOSM_BUS_SVC_STATUS_EINVAL => Some(Self::Einval),
            KOSM_BUS_SVC_STATUS_ENOENT => Some(Self::Enoent),
            KOSM_BUS_SVC_STATUS_ENOSYS => Some(Self::Enosys),
            KOSM_BUS_SVC_STATUS_EIO => Some(Self::Eio),
            _ => None,
        }
    }
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SvcState {
    Offline = KOSM_BUS_SVC_STATE_OFFLINE,
    Ready = KOSM_BUS_SVC_STATE_READY,
    Active = KOSM_BUS_SVC_STATE_ACTIVE,
    Resetting = KOSM_BUS_SVC_STATE_RESETTING,
    Error = KOSM_BUS_SVC_STATE_ERROR,
}

impl SvcState {
    #[must_use]
    pub const fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            KOSM_BUS_SVC_STATE_OFFLINE => Some(Self::Offline),
            KOSM_BUS_SVC_STATE_READY => Some(Self::Ready),
            KOSM_BUS_SVC_STATE_ACTIVE => Some(Self::Active),
            KOSM_BUS_SVC_STATE_RESETTING => Some(Self::Resetting),
            KOSM_BUS_SVC_STATE_ERROR => Some(Self::Error),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// MSI-X Vector Assignments (0..31)
// ---------------------------------------------------------------------------

pub const KOSM_BUS_MSIX_ADMIN: u16 = 0;

pub const KOSM_BUS_MSIX_GPU_BASE: u16 = 1;
pub const KOSM_BUS_MSIX_GPU_COUNT: u16 = 3;

pub const KOSM_BUS_MSIX_INPUT_BASE: u16 = 4;
pub const KOSM_BUS_MSIX_INPUT_COUNT: u16 = 2;

pub const KOSM_BUS_MSIX_FS_BASE: u16 = 6;
pub const KOSM_BUS_MSIX_FS_COUNT: u16 = 4;
pub const KOSM_BUS_MSIX_FS_REP: u16 = 6;
pub const KOSM_BUS_MSIX_FS_FSEVENTS: u16 = 8;
pub const KOSM_BUS_MSIX_FS_NOTIFY: u16 = 8;

pub const KOSM_BUS_MSIX_STREAM_BASE: u16 = 10;
pub const KOSM_BUS_MSIX_STREAM_COUNT: u16 = 6;
pub const KOSM_BUS_MSIX_STREAM_AGENT: u16 = 10;
pub const KOSM_BUS_MSIX_STREAM_CLIPBOARD: u16 = 11;
pub const KOSM_BUS_MSIX_STREAM_DROP: u16 = 12;
pub const KOSM_BUS_MSIX_STREAM_VDEC: u16 = 13;
pub const KOSM_BUS_MSIX_STREAM_APPS: u16 = 14;
pub const KOSM_BUS_MSIX_STREAM_RESERVE: u16 = 15;

pub const KOSM_BUS_MSIX_NET_BASE: u16 = 16;
pub const KOSM_BUS_MSIX_NET_COUNT: u16 = 8;
pub const KOSM_BUS_MSIX_NET_RX_BASE: u16 = 16;
pub const KOSM_BUS_MSIX_NET_RX_COUNT: u16 = 4;
pub const KOSM_BUS_MSIX_NET_TX_BASE: u16 = 20;
pub const KOSM_BUS_MSIX_NET_TX_COUNT: u16 = 4;

pub const KOSM_BUS_MSIX_AUDIO_BASE: u16 = 24;
pub const KOSM_BUS_MSIX_AUDIO_COUNT: u16 = 2;
pub const KOSM_BUS_MSIX_AUDIO_PLAYBACK: u16 = 24;
pub const KOSM_BUS_MSIX_AUDIO_CAPTURE: u16 = 25;

pub const KOSM_BUS_MSIX_MEMCTRL: u16 = 26;

pub const KOSM_BUS_MSIX_RESERVE_BASE: u16 = 27;
pub const KOSM_BUS_MSIX_RESERVE_COUNT: u16 = 5;

// ---------------------------------------------------------------------------
// Default BAR 4 SHM Slice Layout (16 KiB aligned, total <= 64 MiB)
// ---------------------------------------------------------------------------

/// Exact `sizeof(struct ghfs_shm)` from `qemu/mac/virtiofs/wire.h`:
/// 16 KiB header + 64 KiB `inval_paths` + 32 KiB `notify_bufs`
/// + 32 × 528 KiB `slots` + (8 MiB + 16 KiB) `jumbo` = 25,821,184 B (`0x018a_0000`).
pub const KOSM_BUS_GHFS_SHM_MIN_SIZE: u64 = 0x018a_0000;

pub const KOSM_BUS_BAR4_INPUT_OFFSET: u64 = 0x0000_0000;
pub const KOSM_BUS_BAR4_INPUT_SIZE: u64 = 0x0001_0000; // 64 KiB

pub const KOSM_BUS_BAR4_FS_OFFSET: u64 = 0x0001_0000;
pub const KOSM_BUS_BAR4_FS_SIZE: u64 = 0x01a0_0000; // 26 MiB (>= sizeof(ghfs_shm))

pub const KOSM_BUS_BAR4_VDEC_OFFSET: u64 = 0x01a1_0000; // Isolated Seatbelt FD
pub const KOSM_BUS_BAR4_VDEC_SIZE: u64 = 0x0040_0000; // 4 MiB

pub const KOSM_BUS_BAR4_STREAM_OFFSET: u64 = 0x01e1_0000; // Agent/Clip/Drop/Apps
pub const KOSM_BUS_BAR4_STREAM_SIZE: u64 = 0x00c0_0000; // 12 MiB

pub const KOSM_BUS_BAR4_NET_OFFSET: u64 = 0x02a1_0000; // smoltcp MQ TX/RX
pub const KOSM_BUS_BAR4_NET_SIZE: u64 = 0x0100_0000; // 16 MiB

pub const KOSM_BUS_BAR4_AUDIO_OFFSET: u64 = 0x03a1_0000; // PCM Playback + Capture
pub const KOSM_BUS_BAR4_AUDIO_SIZE: u64 = 0x0020_0000; // 2 MiB

pub const KOSM_BUS_BAR4_ADMIN_OFFSET: u64 = 0x03c1_0000; // Admin + MemCtrl
pub const KOSM_BUS_BAR4_ADMIN_SIZE: u64 = 0x0020_0000; // 2 MiB

pub const KOSM_BUS_BAR4_USED_SIZE: u64 = 0x03e1_0000; // 62.0625 MiB < 64 MiB

/// Static description of one POSIX-SHM slice carved out of BAR 4.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bar4Slice {
    pub name: &'static str,
    pub service_id: u32,
    pub offset: u64,
    pub size: u64,
    pub isolated_fd: bool,
}

impl Bar4Slice {
    #[must_use]
    pub const fn end(&self) -> Option<u64> {
        self.offset.checked_add(self.size)
    }
}

/// Default 64 MiB BAR 4 slice partition for Kosm-Bus v1.0.
pub const DEFAULT_BAR4_SLICES: [Bar4Slice; 7] = [
    Bar4Slice {
        name: "input",
        service_id: KOSM_BUS_SVC_INPUT,
        offset: KOSM_BUS_BAR4_INPUT_OFFSET,
        size: KOSM_BUS_BAR4_INPUT_SIZE,
        isolated_fd: false,
    },
    Bar4Slice {
        name: "fs",
        service_id: KOSM_BUS_SVC_FS,
        offset: KOSM_BUS_BAR4_FS_OFFSET,
        size: KOSM_BUS_BAR4_FS_SIZE,
        isolated_fd: false,
    },
    Bar4Slice {
        name: "vdec",
        service_id: KOSM_BUS_SVC_STREAM,
        offset: KOSM_BUS_BAR4_VDEC_OFFSET,
        size: KOSM_BUS_BAR4_VDEC_SIZE,
        isolated_fd: true,
    },
    Bar4Slice {
        name: "stream",
        service_id: KOSM_BUS_SVC_STREAM,
        offset: KOSM_BUS_BAR4_STREAM_OFFSET,
        size: KOSM_BUS_BAR4_STREAM_SIZE,
        isolated_fd: false,
    },
    Bar4Slice {
        name: "net",
        service_id: KOSM_BUS_SVC_NET,
        offset: KOSM_BUS_BAR4_NET_OFFSET,
        size: KOSM_BUS_BAR4_NET_SIZE,
        isolated_fd: false,
    },
    Bar4Slice {
        name: "audio",
        service_id: KOSM_BUS_SVC_AUDIO,
        offset: KOSM_BUS_BAR4_AUDIO_OFFSET,
        size: KOSM_BUS_BAR4_AUDIO_SIZE,
        isolated_fd: false,
    },
    Bar4Slice {
        name: "admin",
        service_id: KOSM_BUS_SVC_ADMIN,
        offset: KOSM_BUS_BAR4_ADMIN_OFFSET,
        size: KOSM_BUS_BAR4_ADMIN_SIZE,
        isolated_fd: false,
    },
];

// ---------------------------------------------------------------------------
// IRQ Coalescing States
// ---------------------------------------------------------------------------

pub const KOSM_IRQ_ALWAYS: u32 = 0;
pub const KOSM_IRQ_ARMED: u32 = 1;
pub const KOSM_IRQ_FIRED: u32 = 2;

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IrqState {
    Always = KOSM_IRQ_ALWAYS,
    Armed = KOSM_IRQ_ARMED,
    Fired = KOSM_IRQ_FIRED,
}

impl IrqState {
    #[must_use]
    pub const fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            KOSM_IRQ_ALWAYS => Some(Self::Always),
            KOSM_IRQ_ARMED => Some(Self::Armed),
            KOSM_IRQ_FIRED => Some(Self::Fired),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Ring, Descriptor, and Admin Page Constants
// ---------------------------------------------------------------------------

/// Ring header magic (`"KRNG"`).
pub const KOSM_BUS_RING_MAGIC: u32 = 0x4b52_4e47;
pub const KOSM_BUS_RING_VERSION: u32 = 1;
pub const KOSM_BUS_RING_MIN_CAPACITY: u32 = 2;
pub const KOSM_BUS_RING_MAX_CAPACITY: u32 = 65_536;

pub const KOSM_BUS_RING_F_IRQ_COALESCE: u32 = 1 << 0;
pub const KOSM_BUS_RING_F_INDIRECT_DATA: u32 = 1 << 1;
pub const KOSM_BUS_RING_F_GUEST_TO_HOST: u32 = 1 << 2;
pub const KOSM_BUS_RING_F_HOST_TO_GUEST: u32 = 1 << 3;

pub const KOSM_BUS_DESC_F_RESPONSE: u16 = 1 << 0;
pub const KOSM_BUS_DESC_F_INDIRECT: u16 = 1 << 1;
pub const KOSM_BUS_DESC_F_INLINE: u16 = 1 << 2;
pub const KOSM_BUS_DESC_F_MORE: u16 = 1 << 3;
pub const KOSM_BUS_DESC_F_URGENT: u16 = 1 << 4;
pub const KOSM_BUS_DESC_F_ERROR: u16 = 1 << 5;
pub const KOSM_BUS_DESC_F_NO_REPLY: u16 = 1 << 6;

/// Admin page magic (`"KADM"`).
pub const KOSM_BUS_ADMIN_MAGIC: u32 = 0x4b41_444d;
pub const KOSM_BUS_ADMIN_PAGE_SIZE: u32 = 4096;

pub const KOSM_BUS_HOST_STARTING: u32 = 0;
pub const KOSM_BUS_HOST_READY: u32 = 1;
pub const KOSM_BUS_HOST_PAUSED: u32 = 2;
pub const KOSM_BUS_HOST_GONE: u32 = 3;

pub const KOSM_BUS_PRESSURE_NORMAL: u32 = 0;
pub const KOSM_BUS_PRESSURE_WARN: u32 = 1;
pub const KOSM_BUS_PRESSURE_CRITICAL: u32 = 2;
pub const KOSM_BUS_PRESSURE_EMERGENCY: u32 = 3;

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HostState {
    Starting = KOSM_BUS_HOST_STARTING,
    Ready = KOSM_BUS_HOST_READY,
    Paused = KOSM_BUS_HOST_PAUSED,
    Gone = KOSM_BUS_HOST_GONE,
}

impl HostState {
    #[must_use]
    pub const fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            KOSM_BUS_HOST_STARTING => Some(Self::Starting),
            KOSM_BUS_HOST_READY => Some(Self::Ready),
            KOSM_BUS_HOST_PAUSED => Some(Self::Paused),
            KOSM_BUS_HOST_GONE => Some(Self::Gone),
            _ => None,
        }
    }
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PressureLevel {
    Normal = KOSM_BUS_PRESSURE_NORMAL,
    Warn = KOSM_BUS_PRESSURE_WARN,
    Critical = KOSM_BUS_PRESSURE_CRITICAL,
    Emergency = KOSM_BUS_PRESSURE_EMERGENCY,
}

impl PressureLevel {
    #[must_use]
    pub const fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            KOSM_BUS_PRESSURE_NORMAL => Some(Self::Normal),
            KOSM_BUS_PRESSURE_WARN => Some(Self::Warn),
            KOSM_BUS_PRESSURE_CRITICAL => Some(Self::Critical),
            KOSM_BUS_PRESSURE_EMERGENCY => Some(Self::Emergency),
            _ => None,
        }
    }
}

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
// Service 3 (FS) BAR 4 Slice Sub-Layout (26 MiB at BAR4 + 0x0001_0000)
// ---------------------------------------------------------------------------

/// Magic inside `struct ghfs_shm_header` (`"KOSMFS02"`).
pub const KOSM_FS_GHFS_SHM_MAGIC: u64 = 0x4b4f_534d_4653_3032;
pub const KOSM_FS_GHFS_SHM_VERSION: u32 = 2;
/// Exact `sizeof(struct ghfs_shm)` from `qemu/mac/virtiofs/wire.h` (25,821,184 B).
pub const KOSM_FS_GHFS_SHM_SIZE: u32 = 0x018a_0000;
pub const KOSM_FS_DEPTH: u32 = 32;
pub const KOSM_FS_SLOT_BYTES: u32 = 528 * 1024;
pub const KOSM_FS_SLOT_MAX_READ: u32 = 512 * 1024;
pub const KOSM_FS_MAX_WRITE: u32 = 256 * 1024;
pub const KOSM_FS_MAX_READ: u32 = 8 * 1024 * 1024;
pub const KOSM_FS_JUMBO_BYTES: u32 = 8 * 1024 * 1024 + 16 * 1024;
pub const KOSM_FS_INVAL_RING: u32 = 64;
pub const KOSM_FS_INVAL_PATH_MAX: u32 = 1024;
pub const KOSM_FS_NOTIFY_RING: u32 = 64;
pub const KOSM_FS_NOTIFY_BYTES: u32 = 512;

/// Exact byte offsets of regions inside `struct ghfs_shm` (`qemu/mac/virtiofs/wire.h`).
pub const KOSM_FS_GHFS_HDR_OFF: u32 = 0x0000_0000;
pub const KOSM_FS_GHFS_INVAL_PATHS_OFF: u32 = 0x0000_4000;
pub const KOSM_FS_GHFS_NOTIFY_BUFS_OFF: u32 = 0x0001_4000;
pub const KOSM_FS_GHFS_SLOTS_OFF: u32 = 0x0001_c000;
pub const KOSM_FS_GHFS_JUMBO_OFF: u32 = 0x0109_c000;

/// Control header magic (`"KFSM"`).
pub const KOSM_FS_CTRL_MAGIC: u32 = 0x4b46_534d;
pub const KOSM_FS_CTRL_VERSION: u32 = 1;
pub const KOSM_FS_TAG_LEN: usize = 32;

pub const KOSM_FS_F_WRITABLE: u32 = 1 << 0;
pub const KOSM_FS_F_PROJECT: u32 = 1 << 1;
pub const KOSM_FS_F_NOFLUSH: u32 = 1 << 2;
pub const KOSM_FS_F_QUARANTINE: u32 = 1 << 3;

pub const KOSM_FS_QUEUE_REQ: u32 = 0;
pub const KOSM_FS_QUEUE_NOTIFY: u32 = 1;
pub const KOSM_FS_NUM_QUEUES: u32 = 2;

/// Trailing 1 MiB `[0x0190_0000 .. 0x01a0_0000)` inside the 26 MiB FS BAR 4 slice,
/// unmapped by `guesthouse-fsd` and shared between guest `kosm_fs.ko` and `kosm-bus-host`.
pub const KOSM_FS_CTRL_OFF: u32 = 0x0190_0000;
pub const KOSM_FS_REQ_RING_OFF: u32 = 0x0190_4000;
pub const KOSM_FS_REP_RING_OFF: u32 = 0x0190_8000;
pub const KOSM_FS_NOTIFY_RING_OFF: u32 = 0x0190_c000;
pub const KOSM_FS_RING_REGION_SIZE: u32 = 0x0000_4000;
pub const KOSM_FS_RING_CAPACITY: u32 = 64;
/// Descriptor array offset inside each 16 KiB FS ring region (`sizeof(KosmRingHdr) == 512`).
pub const KOSM_FS_RING_DESC_OFF: u32 = 512;

pub const KOSM_FS_REQ_F_JUMBO: u16 = 1 << 0;
pub const KOSM_FS_REQ_F_FORGET: u16 = 1 << 1;
pub const KOSM_FS_REP_F_JUMBO: u16 = 1 << 0;

/// Returns the byte offset of `ghfs_shm.slots[slot]` inside the BAR 4 FS slice,
/// or `None` if `slot >= KOSM_FS_DEPTH`.
#[must_use]
pub const fn fs_slot_offset(slot: u16) -> Option<u32> {
    if (slot as u32) >= KOSM_FS_DEPTH {
        return None;
    }
    Some(KOSM_FS_GHFS_SLOTS_OFF + (slot as u32) * KOSM_FS_SLOT_BYTES)
}

/// Returns the byte offset of `ghfs_shm.inval_paths[slot]` inside the BAR 4 FS slice,
/// or `None` if `slot >= KOSM_FS_INVAL_RING`.
#[must_use]
pub const fn fs_inval_path_offset(slot: u16) -> Option<u32> {
    if (slot as u32) >= KOSM_FS_INVAL_RING {
        return None;
    }
    Some(KOSM_FS_GHFS_INVAL_PATHS_OFF + (slot as u32) * KOSM_FS_INVAL_PATH_MAX)
}

/// Returns the byte offset of `ghfs_shm.notify_bufs[slot]` inside the BAR 4 FS slice,
/// or `None` if `slot >= KOSM_FS_NOTIFY_RING`.
#[must_use]
pub const fn fs_notify_buf_offset(slot: u16) -> Option<u32> {
    if (slot as u32) >= KOSM_FS_NOTIFY_RING {
        return None;
    }
    Some(KOSM_FS_GHFS_NOTIFY_BUFS_OFF + (slot as u32) * KOSM_FS_NOTIFY_BYTES)
}

/// Service 3 (FS) control header at `KOSM_FS_CTRL_OFF` (256 bytes, fits inside 16 KiB page).
#[repr(C)]
pub struct KosmFsCtrlHeader {
    pub magic: AtomicU32,
    pub version: AtomicU32,
    pub flags: AtomicU32,
    pub cache_ms: AtomicU32,
    pub max_read: AtomicU32,
    pub max_write: AtomicU32,
    pub depth: AtomicU32,
    _pad0: u32,
    pub fsd_epoch: AtomicU64,
    pub host_restarts: AtomicU64,
    pub req_ring_off: AtomicU32,
    pub rep_ring_off: AtomicU32,
    pub notify_ring_off: AtomicU32,
    pub slots_off: AtomicU32,
    pub jumbo_off: AtomicU32,
    pub notify_bufs_off: AtomicU32,
    pub tag: [AtomicU8; KOSM_FS_TAG_LEN],
    _reserved: [u8; 152],
}

impl KosmFsCtrlHeader {
    #[must_use]
    pub const fn new_zeroed() -> Self {
        Self {
            magic: AtomicU32::new(0),
            version: AtomicU32::new(0),
            flags: AtomicU32::new(0),
            cache_ms: AtomicU32::new(0),
            max_read: AtomicU32::new(0),
            max_write: AtomicU32::new(0),
            depth: AtomicU32::new(0),
            _pad0: 0,
            fsd_epoch: AtomicU64::new(0),
            host_restarts: AtomicU64::new(0),
            req_ring_off: AtomicU32::new(0),
            rep_ring_off: AtomicU32::new(0),
            notify_ring_off: AtomicU32::new(0),
            slots_off: AtomicU32::new(0),
            jumbo_off: AtomicU32::new(0),
            notify_bufs_off: AtomicU32::new(0),
            tag: [const { AtomicU8::new(0) }; KOSM_FS_TAG_LEN],
            _reserved: [0; 152],
        }
    }

    /// Writes a NUL-padded mount tag (truncated to 31 bytes + NUL if longer).
    pub fn set_tag(&self, bytes: &[u8]) {
        let limit = bytes.len().min(KOSM_FS_TAG_LEN - 1);
        for (i, slot) in self.tag.iter().enumerate() {
            let v = if i < limit { bytes[i] } else { 0 };
            slot.store(v, Ordering::Relaxed);
        }
    }

    /// Reads the raw 32-byte tag buffer.
    #[must_use]
    pub fn tag_bytes(&self) -> [u8; KOSM_FS_TAG_LEN] {
        let mut out = [0u8; KOSM_FS_TAG_LEN];
        for (dst, src) in out.iter_mut().zip(self.tag.iter()) {
            *dst = src.load(Ordering::Relaxed);
        }
        out
    }
}

/// Service 3 (FS) request descriptor (32 bytes, guest -> host).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KosmFsReqDesc {
    pub token: u64,
    pub len: u32,
    pub aux: u32,
    pub slot: u16,
    pub flags: u16,
    pub _pad: u32,
    pub _reserved: u64,
}

/// Service 3 (FS) reply descriptor (32 bytes, host -> guest).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KosmFsRepDesc {
    pub token: u64,
    pub len: u32,
    pub error: i32,
    pub slot: u16,
    pub flags: u16,
    pub _pad: u32,
    pub _reserved: u64,
}

/// Service 3 (FS) async notify descriptor (32 bytes, host -> guest).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KosmFsNotifyDesc {
    pub seq: u64,
    pub len: u32,
    pub notify_code: i32,
    pub slot: u16,
    pub flags: u16,
    pub _pad: u32,
    pub _reserved: u64,
}

// ---------------------------------------------------------------------------
// Service 5 (Net) BAR 4 Slice Sub-Layout (16 MiB at BAR4 + 0x02a1_0000)
// ---------------------------------------------------------------------------

/// Net header magic (`"KNET"`).
pub const KOSM_NET_MAGIC: u32 = 0x4b4e_4554;
pub const KOSM_NET_VERSION: u32 = 1;
pub const KOSM_NET_MAX_QUEUES: u32 = 4;
pub const KOSM_NET_DEFAULT_QUEUES: u32 = 2;
pub const KOSM_NET_TX_QUEUE_BASE: u32 = 0;
pub const KOSM_NET_RX_QUEUE_BASE: u32 = 4;
pub const KOSM_NET_MAX_DOORBELL_QUEUES: u32 = KOSM_NET_MAX_QUEUES * 2;
pub const KOSM_NET_RING_ENTRIES: u16 = 512;

pub const KOSM_NET_MIN_MTU: u32 = 68;
pub const KOSM_NET_DEFAULT_MTU: u32 = 32_768;
pub const KOSM_NET_MAX_MTU: u32 = 65_535;
pub const KOSM_NET_MIN_FRAME_LEN: u32 = 14;
pub const KOSM_NET_MAX_FRAME_LEN: u32 = 65_535;
pub const KOSM_NET_ARENA_ALIGN: u32 = 64;

pub const KOSM_NET_F_CSUM: u32 = 1 << 0;
pub const KOSM_NET_F_TSO4: u32 = 1 << 1;
pub const KOSM_NET_F_TSO6: u32 = 1 << 2;
pub const KOSM_NET_F_GRO: u32 = 1 << 3;
pub const KOSM_NET_F_MTU: u32 = 1 << 4;
pub const KOSM_NET_F_HOST_LOOPBACK_OFF: u32 = 1 << 5;

pub const KOSM_NET_LINK_UP: u32 = 1 << 0;

pub const KOSM_NET_DESC_F_NEEDS_CSUM: u16 = 1 << 0;
pub const KOSM_NET_DESC_F_DATA_VALID: u16 = 1 << 1;
pub const KOSM_NET_DESC_F_GSO_TCPV4: u16 = 1 << 2;
pub const KOSM_NET_DESC_F_GSO_TCPV6: u16 = 1 << 3;
pub const KOSM_NET_DESC_F_WRAPPED: u16 = 1 << 4;

/// Packs an IPv4 address `(a.b.c.d)` into a host-order big-endian `u32`
/// (`(a << 24) | (b << 16) | (c << 8) | d`, matching `Ipv4Addr::to_bits()`).
#[must_use]
pub const fn kosm_net_ipv4(a: u8, b: u8, c: u8, d: u8) -> u32 {
    u32::from_be_bytes([a, b, c, d])
}

pub const KOSM_NET_DEFAULT_GUEST_IPV4: u32 = kosm_net_ipv4(10, 0, 2, 15);
pub const KOSM_NET_DEFAULT_GW_IPV4: u32 = kosm_net_ipv4(10, 0, 2, 2);
pub const KOSM_NET_DEFAULT_DNS_IPV4: u32 = kosm_net_ipv4(10, 0, 2, 3);
pub const KOSM_NET_DEFAULT_MASK_IPV4: u32 = kosm_net_ipv4(255, 255, 255, 0);

pub const KOSM_NET_HDR_OFF: u32 = 0x0000_0000;
pub const KOSM_NET_RINGS_BASE_OFF: u32 = 0x0000_4000;
pub const KOSM_NET_RING_REGION_SIZE: u32 = 0x0000_8000; // 32 KiB per ring
/// Offset of `KosmNetRingCtrl` inside each 32 KiB ring region (`sizeof(KosmRingHdr) == 512`).
pub const KOSM_NET_RING_CTRL_OFF: u32 = 512;
/// Offset of the 512-entry `KosmNetDesc` array inside each 32 KiB ring region (`512 + 128`).
pub const KOSM_NET_RING_DESC_OFF: u32 = 640;
pub const KOSM_NET_ARENAS_BASE_OFF: u32 = 0x0004_4000;
pub const KOSM_NET_ARENAS_TOTAL_SIZE: u32 = 0x00f0_0000; // 15 MiB
pub const KOSM_NET_ARENA_SIZE_1Q: u32 = 0x0078_0000; // 2 x 7.5 MiB
pub const KOSM_NET_ARENA_SIZE_2Q: u32 = 0x003c_0000; // 4 x 3.75 MiB (3,932,160 B)
pub const KOSM_NET_ARENA_SIZE_3Q: u32 = 0x0028_0000; // 6 x 2.5 MiB
pub const KOSM_NET_ARENA_SIZE_4Q: u32 = 0x001e_0000; // 8 x 1.875 MiB (1,966,080 B)

/// Returns the Doorbell Page 5 TX queue index (`0..3`) for queue pair `q`.
#[must_use]
pub const fn net_tx_queue(q: u32) -> Option<u32> {
    if q >= KOSM_NET_MAX_QUEUES {
        return None;
    }
    Some(KOSM_NET_TX_QUEUE_BASE + q)
}

/// Returns the Doorbell Page 5 RX queue index (`4..7`) for queue pair `q`.
#[must_use]
pub const fn net_rx_queue(q: u32) -> Option<u32> {
    if q >= KOSM_NET_MAX_QUEUES {
        return None;
    }
    Some(KOSM_NET_RX_QUEUE_BASE + q)
}

/// Returns the BAR 4 Net slice offset of TX ring `q` (`0..3`).
#[must_use]
pub const fn net_tx_ring_offset(q: u32) -> Option<u32> {
    if q >= KOSM_NET_MAX_QUEUES {
        return None;
    }
    Some(KOSM_NET_RINGS_BASE_OFF + q * KOSM_NET_RING_REGION_SIZE)
}

/// Returns the BAR 4 Net slice offset of RX ring `q` (`0..3`).
#[must_use]
pub const fn net_rx_ring_offset(q: u32) -> Option<u32> {
    if q >= KOSM_NET_MAX_QUEUES {
        return None;
    }
    Some(KOSM_NET_RINGS_BASE_OFF + (KOSM_NET_MAX_QUEUES + q) * KOSM_NET_RING_REGION_SIZE)
}

/// Returns the per-ring circular data arena size in bytes for `num_queues` (`1..=4`).
#[must_use]
pub const fn net_arena_size_for_queues(num_queues: u16) -> Option<u32> {
    match num_queues {
        1 => Some(KOSM_NET_ARENA_SIZE_1Q),
        2 => Some(KOSM_NET_ARENA_SIZE_2Q),
        3 => Some(KOSM_NET_ARENA_SIZE_3Q),
        4 => Some(KOSM_NET_ARENA_SIZE_4Q),
        _ => None,
    }
}

/// Service 5 (Net) Page 0 header (256 bytes, fits inside 16 KiB page).
#[repr(C)]
pub struct KosmNetHeader {
    pub magic: AtomicU32,
    pub version: AtomicU32,
    pub features: AtomicU32,
    pub link_state: AtomicU32,
    pub mtu: AtomicU32,
    pub num_queues: AtomicU16,
    pub ring_entries: AtomicU16,
    pub mac: [AtomicU8; 6],
    _pad0: u16,
    pub tx_ring_off: [AtomicU32; KOSM_NET_MAX_QUEUES as usize],
    pub rx_ring_off: [AtomicU32; KOSM_NET_MAX_QUEUES as usize],
    pub tx_arena_off: [AtomicU32; KOSM_NET_MAX_QUEUES as usize],
    pub rx_arena_off: [AtomicU32; KOSM_NET_MAX_QUEUES as usize],
    pub tx_arena_size: AtomicU32,
    pub rx_arena_size: AtomicU32,
    pub guest_ipv4: AtomicU32,
    pub gw_ipv4: AtomicU32,
    pub dns_ipv4: AtomicU32,
    pub mask_ipv4: AtomicU32,
    _reserved: [u8; 136],
}

impl KosmNetHeader {
    #[must_use]
    pub const fn new_zeroed() -> Self {
        Self {
            magic: AtomicU32::new(0),
            version: AtomicU32::new(0),
            features: AtomicU32::new(0),
            link_state: AtomicU32::new(0),
            mtu: AtomicU32::new(0),
            num_queues: AtomicU16::new(0),
            ring_entries: AtomicU16::new(0),
            mac: [const { AtomicU8::new(0) }; 6],
            _pad0: 0,
            tx_ring_off: [const { AtomicU32::new(0) }; KOSM_NET_MAX_QUEUES as usize],
            rx_ring_off: [const { AtomicU32::new(0) }; KOSM_NET_MAX_QUEUES as usize],
            tx_arena_off: [const { AtomicU32::new(0) }; KOSM_NET_MAX_QUEUES as usize],
            rx_arena_off: [const { AtomicU32::new(0) }; KOSM_NET_MAX_QUEUES as usize],
            tx_arena_size: AtomicU32::new(0),
            rx_arena_size: AtomicU32::new(0),
            guest_ipv4: AtomicU32::new(0),
            gw_ipv4: AtomicU32::new(0),
            dns_ipv4: AtomicU32::new(0),
            mask_ipv4: AtomicU32::new(0),
            _reserved: [0; 136],
        }
    }

    pub fn set_mac(&self, mac: [u8; 6]) {
        for (dst, src) in self.mac.iter().zip(mac.iter()) {
            dst.store(*src, Ordering::Relaxed);
        }
    }

    #[must_use]
    pub fn mac_bytes(&self) -> [u8; 6] {
        let mut out = [0u8; 6];
        for (dst, src) in out.iter_mut().zip(self.mac.iter()) {
            *dst = src.load(Ordering::Relaxed);
        }
        out
    }
}

/// Per-ring Net consumer arena cursor and packet statistics (128 bytes = 1 cache line at +512).
#[repr(C)]
pub struct KosmNetRingCtrl {
    pub arena_tail: AtomicU32,
    _pad0: u32,
    pub packets: AtomicU64,
    pub bytes: AtomicU64,
    pub drops: AtomicU64,
    _reserved: [u8; 96],
}

impl KosmNetRingCtrl {
    #[must_use]
    pub const fn new_zeroed() -> Self {
        Self {
            arena_tail: AtomicU32::new(0),
            _pad0: 0,
            packets: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            drops: AtomicU64::new(0),
            _reserved: [0; 96],
        }
    }
}

/// Service 5 (Net) packet descriptor (32 bytes, 512 entries per ring starting at +640).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KosmNetDesc {
    pub data_off: u32,
    pub data_len: u32,
    pub arena_next: u32,
    pub flags: u16,
    pub hdr_len: u16,
    pub csum_start: u16,
    pub csum_offset: u16,
    pub gso_size: u16,
    pub _pad: u16,
    pub _reserved: u64,
}

// ---------------------------------------------------------------------------
// Service 6 (Audio) BAR 4 Slice Sub-Layout (2 MiB at BAR4 + 0x03a1_0000)
// ---------------------------------------------------------------------------

/// Audio header magic (`"KAUD"`).
pub const KOSM_AUDIO_MAGIC: u32 = 0x4b41_5544;
pub const KOSM_AUDIO_VERSION: u32 = 1;

pub const KOSM_AUDIO_CAP_PLAYBACK: u32 = 1 << 0;
pub const KOSM_AUDIO_CAP_CAPTURE: u32 = 1 << 1;
pub const KOSM_AUDIO_CAP_FMT_S16_LE: u32 = 1 << 2;
pub const KOSM_AUDIO_CAP_FMT_F32_LE: u32 = 1 << 3;

pub const KOSM_AUDIO_FMT_S16_LE: u16 = 1;
pub const KOSM_AUDIO_FMT_F32_LE: u16 = 2;

pub const KOSM_AUDIO_DEFAULT_RATE: u32 = 48_000;
pub const KOSM_AUDIO_DEFAULT_CHANNELS: u16 = 2;
pub const KOSM_AUDIO_DEFAULT_PERIOD_FRAMES: u32 = 256;
pub const KOSM_AUDIO_DEFAULT_VOLUME: u32 = 204;
pub const KOSM_AUDIO_MAX_VOLUME: u32 = 255;

pub const KOSM_AUDIO_QUEUE_PLAYBACK: u32 = 0;
pub const KOSM_AUDIO_QUEUE_CAPTURE: u32 = 1;
pub const KOSM_AUDIO_NUM_QUEUES: u32 = 2;

pub const KOSM_AUDIO_HDR_OFF: u32 = 0x0000_0000;
/// Offset of the 512 KiB PCM buffer inside each Audio ring region (16 KiB, matching Stream).
pub const KOSM_AUDIO_RING_DATA_OFF: u32 = KOSM_BUS_PAGE_SIZE;
pub const KOSM_AUDIO_PLAYBACK_RING_OFF: u32 = 0x0001_0000;
pub const KOSM_AUDIO_PLAYBACK_RING_CAP: u32 = 0x0008_0000;
pub const KOSM_AUDIO_PLAYBACK_REGION_SIZE: u32 = 0x0008_4000;
pub const KOSM_AUDIO_CAPTURE_RING_OFF: u32 = 0x000a_0000;
pub const KOSM_AUDIO_CAPTURE_RING_CAP: u32 = 0x0008_0000;
pub const KOSM_AUDIO_CAPTURE_REGION_SIZE: u32 = 0x0008_4000;

/// Service 6 (Audio) Page 0 header (256 bytes, fits inside 16 KiB page).
#[repr(C)]
pub struct KosmAudioHeader {
    pub magic: AtomicU32,
    pub version: AtomicU32,
    pub capabilities: AtomicU32,
    pub playback_rate: AtomicU32,
    pub playback_channels: AtomicU16,
    pub playback_format: AtomicU16,
    pub playback_period_frames: AtomicU32,
    pub capture_rate: AtomicU32,
    pub capture_channels: AtomicU16,
    pub capture_format: AtomicU16,
    pub capture_period_frames: AtomicU32,
    pub mixer_volume: AtomicU32,
    pub mixer_muted: AtomicU32,
    pub playback_active: AtomicU32,
    pub capture_active: AtomicU32,
    pub host_playback_running: AtomicU32,
    pub host_capture_running: AtomicU32,
    pub playback_ring_off: AtomicU32,
    pub playback_ring_cap: AtomicU32,
    pub capture_ring_off: AtomicU32,
    pub capture_ring_cap: AtomicU32,
    _pad0: u32,
    pub playback_frames_consumed: AtomicU64,
    pub playback_underruns: AtomicU64,
    pub capture_frames_produced: AtomicU64,
    pub capture_overruns: AtomicU64,
    _reserved: [u8; 144],
}

impl KosmAudioHeader {
    #[must_use]
    pub const fn new_zeroed() -> Self {
        Self {
            magic: AtomicU32::new(0),
            version: AtomicU32::new(0),
            capabilities: AtomicU32::new(0),
            playback_rate: AtomicU32::new(0),
            playback_channels: AtomicU16::new(0),
            playback_format: AtomicU16::new(0),
            playback_period_frames: AtomicU32::new(0),
            capture_rate: AtomicU32::new(0),
            capture_channels: AtomicU16::new(0),
            capture_format: AtomicU16::new(0),
            capture_period_frames: AtomicU32::new(0),
            mixer_volume: AtomicU32::new(0),
            mixer_muted: AtomicU32::new(0),
            playback_active: AtomicU32::new(0),
            capture_active: AtomicU32::new(0),
            host_playback_running: AtomicU32::new(0),
            host_capture_running: AtomicU32::new(0),
            playback_ring_off: AtomicU32::new(0),
            playback_ring_cap: AtomicU32::new(0),
            capture_ring_off: AtomicU32::new(0),
            capture_ring_cap: AtomicU32::new(0),
            _pad0: 0,
            playback_frames_consumed: AtomicU64::new(0),
            playback_underruns: AtomicU64::new(0),
            capture_frames_produced: AtomicU64::new(0),
            capture_overruns: AtomicU64::new(0),
            _reserved: [0; 144],
        }
    }
}

// ---------------------------------------------------------------------------
// Wire Structures (#[repr(C)], matching include/kosm_bus_proto.h)
// ---------------------------------------------------------------------------

/// Service Directory entry (64 bytes, 16 entries at BAR 0 `0x1000..0x13FF`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KosmSvcDesc {
    pub service_id: u32,
    pub version: u32,
    pub flags: u32,
    pub state: u32,
    pub num_queues: u16,
    pub msix_base: u16,
    pub msix_count: u16,
    pub doorbell_page: u16,
    pub shm_offset: u64,
    pub shm_size: u64,
    pub features: u64,
    pub epoch: u32,
    pub doorbell_stride: u32,
    pub max_ring_entries: u32,
    pub reserved: u32,
}

/// Shared-memory SPSC ring header (512 bytes = 4 × 128 B cache lines).
///
/// All runtime-shared fields use atomic types so concurrent access across
/// guest/host shared memory is race-free under the Rust memory model.
#[repr(C)]
pub struct KosmRingHdr {
    // Line 0 (0..128): Geometry & identity (immutable after bind)
    pub magic: AtomicU32,
    pub version: AtomicU32,
    pub service_id: AtomicU32,
    pub queue_id: AtomicU32,
    pub capacity: AtomicU32,
    pub entry_size: AtomicU32,
    pub desc_offset: AtomicU32,
    pub data_offset: AtomicU32,
    pub data_size: AtomicU32,
    pub flags: AtomicU32,
    pub msix_vector: AtomicU32,
    pub doorbell_offset: AtomicU32,
    pub region_size: AtomicU64,
    _pad0: [u8; 72],

    // Line 1 (128..256): Producer-owned hot cache line
    pub head: AtomicU64,
    pub prod_sleeping: AtomicU32,
    pub prod_epoch: AtomicU32,
    pub prod_kicks: AtomicU64,
    pub prod_full: AtomicU64,
    _pad1: [u8; 96],

    // Line 2 (256..384): Consumer-owned hot cache line
    pub tail: AtomicU64,
    pub cons_sleeping: AtomicU32,
    pub irq_state: AtomicU32,
    pub epoch: AtomicU32,
    pub cons_flags: AtomicU32,
    pub cons_irqs: AtomicU64,
    pub cons_batches: AtomicU64,
    _pad2: [u8; 88],

    // Line 3 (384..512): Service-private state
    pub svc_state: [AtomicU8; 128],
}

impl KosmRingHdr {
    /// Creates a zero-initialized ring header.
    #[must_use]
    pub const fn new_zeroed() -> Self {
        Self {
            magic: AtomicU32::new(0),
            version: AtomicU32::new(0),
            service_id: AtomicU32::new(0),
            queue_id: AtomicU32::new(0),
            capacity: AtomicU32::new(0),
            entry_size: AtomicU32::new(0),
            desc_offset: AtomicU32::new(0),
            data_offset: AtomicU32::new(0),
            data_size: AtomicU32::new(0),
            flags: AtomicU32::new(0),
            msix_vector: AtomicU32::new(KOSM_BUS_MSIX_NONE),
            doorbell_offset: AtomicU32::new(0),
            region_size: AtomicU64::new(0),
            _pad0: [0; 72],
            head: AtomicU64::new(0),
            prod_sleeping: AtomicU32::new(0),
            prod_epoch: AtomicU32::new(0),
            prod_kicks: AtomicU64::new(0),
            prod_full: AtomicU64::new(0),
            _pad1: [0; 96],
            tail: AtomicU64::new(0),
            cons_sleeping: AtomicU32::new(0),
            irq_state: AtomicU32::new(KOSM_IRQ_ALWAYS),
            epoch: AtomicU32::new(0),
            cons_flags: AtomicU32::new(0),
            cons_irqs: AtomicU64::new(0),
            cons_batches: AtomicU64::new(0),
            _pad2: [0; 88],
            svc_state: [const { AtomicU8::new(0) }; 128],
        }
    }

    /// Atomically snapshots Line 0 geometry fields to eliminate TOCTOU races
    /// when validating a shared-memory ring header.
    #[must_use]
    pub fn snapshot_geometry(&self) -> RingGeometry {
        RingGeometry {
            magic: self.magic.load(Ordering::Acquire),
            version: self.version.load(Ordering::Relaxed),
            service_id: self.service_id.load(Ordering::Relaxed),
            queue_id: self.queue_id.load(Ordering::Relaxed),
            capacity: self.capacity.load(Ordering::Relaxed),
            entry_size: self.entry_size.load(Ordering::Relaxed),
            desc_offset: self.desc_offset.load(Ordering::Relaxed),
            data_offset: self.data_offset.load(Ordering::Relaxed),
            data_size: self.data_size.load(Ordering::Relaxed),
            flags: self.flags.load(Ordering::Relaxed),
            msix_vector: self.msix_vector.load(Ordering::Relaxed),
            doorbell_offset: self.doorbell_offset.load(Ordering::Relaxed),
            region_size: self.region_size.load(Ordering::Relaxed),
        }
    }

    /// Writes geometry fields to Line 0 and publishes `magic` last with
    /// release ordering.
    pub fn publish_geometry(&self, geom: &RingGeometry) {
        self.version.store(geom.version, Ordering::Relaxed);
        self.service_id.store(geom.service_id, Ordering::Relaxed);
        self.queue_id.store(geom.queue_id, Ordering::Relaxed);
        self.capacity.store(geom.capacity, Ordering::Relaxed);
        self.entry_size.store(geom.entry_size, Ordering::Relaxed);
        self.desc_offset.store(geom.desc_offset, Ordering::Relaxed);
        self.data_offset.store(geom.data_offset, Ordering::Relaxed);
        self.data_size.store(geom.data_size, Ordering::Relaxed);
        self.flags.store(geom.flags, Ordering::Relaxed);
        self.msix_vector.store(geom.msix_vector, Ordering::Relaxed);
        self.doorbell_offset
            .store(geom.doorbell_offset, Ordering::Relaxed);
        self.region_size.store(geom.region_size, Ordering::Relaxed);
        self.magic.store(geom.magic, Ordering::Release);
    }

    /// Atomically loads a 4-byte-aligned little-endian `u32` from Line 3 `svc_state`.
    ///
    /// # Panics
    /// Panics if `byte_offset` is not 4-byte aligned or `byte_offset + 4 > 128`.
    #[inline]
    #[must_use]
    pub fn svc_state_load_u32(&self, byte_offset: usize, order: Ordering) -> u32 {
        assert!(byte_offset.is_multiple_of(4) && byte_offset + 4 <= self.svc_state.len());
        let ptr = core::ptr::addr_of!(self.svc_state[byte_offset]).cast::<u32>().cast_mut();
        // SAFETY: `KosmRingHdr` is 8-byte aligned, `svc_state` is at offset 384 (multiple of 8),
        // `byte_offset` is a multiple of 4 and within bounds, and all accesses to this 4-byte
        // slot use atomic operations via `AtomicU32` on little-endian targets.
        unsafe { AtomicU32::from_ptr(ptr).load(order) }
    }

    /// Atomically stores a 4-byte-aligned little-endian `u32` into Line 3 `svc_state`.
    ///
    /// # Panics
    /// Panics if `byte_offset` is not 4-byte aligned or `byte_offset + 4 > 128`.
    #[inline]
    pub fn svc_state_store_u32(&self, byte_offset: usize, val: u32, order: Ordering) {
        assert!(byte_offset.is_multiple_of(4) && byte_offset + 4 <= self.svc_state.len());
        let ptr = core::ptr::addr_of!(self.svc_state[byte_offset]).cast::<u32>().cast_mut();
        // SAFETY: `KosmRingHdr` is 8-byte aligned, `svc_state` is at offset 384 (multiple of 8),
        // `byte_offset` is a multiple of 4 and within bounds, and `AtomicU8` uses `UnsafeCell`.
        unsafe { AtomicU32::from_ptr(ptr).store(val, order) }
    }
}

/// Generic 32-byte ring descriptor.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KosmDesc {
    pub cookie: u64,
    pub offset: u32,
    pub len: u32,
    pub opcode: u16,
    pub flags: u16,
    pub status_or_aux: i32,
    pub meta: u64,
}

/// Shared Admin Page (4096 bytes), carrying host identity, clock seqlock,
/// host memory pressure telemetry, and per-service live epochs/states.
#[repr(C)]
pub struct KosmAdminPage {
    // Line 0 (0..128): Hub identity and negotiated features
    pub magic: AtomicU32,
    pub version: AtomicU32,
    pub host_epoch: AtomicU32,
    pub host_state: AtomicU32,
    pub active_features: AtomicU64,
    pub num_services: AtomicU32,
    pub reserved0: AtomicU32,
    _pad0: [u8; 96],

    // Line 1 (128..256): Clock seqlock (odd clock_seq while updating)
    pub clock_seq: AtomicU32,
    pub clock_flags: AtomicU32,
    pub vtimer_offset: AtomicU64,
    pub host_counter: AtomicU64,
    pub counter_frequency: AtomicU64,
    pub host_wall_ns: AtomicU64,
    _pad1: [u8; 88],

    // Line 2 (256..384): Host memory pressure & MemCtrl telemetry
    pub host_pressure_level: AtomicU32,
    pub memctrl_flags: AtomicU32,
    pub host_available_bytes: AtomicU64,
    pub guest_target_bytes: AtomicU64,
    pub hostmem_used_bytes: AtomicU64,
    _pad2: [u8; 96],

    // Line 3 (384..512): Per-service live epochs and states
    pub service_epochs: [AtomicU32; KOSM_BUS_MAX_SERVICES as usize],
    pub service_states: [AtomicU32; KOSM_BUS_MAX_SERVICES as usize],

    // Lines 4..31 (512..4096): Reserved for v1.x extensions
    _reserved_tail: [u8; KOSM_BUS_ADMIN_PAGE_SIZE as usize - 512],
}

/// Consistent snapshot read from `KosmAdminPage`'s clock seqlock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClockSnapshot {
    pub vtimer_offset: u64,
    pub host_counter: u64,
    pub counter_frequency: u64,
    pub host_wall_ns: u64,
}

impl KosmAdminPage {
    /// Creates a zero-initialized admin page.
    #[must_use]
    pub const fn new_zeroed() -> Self {
        Self {
            magic: AtomicU32::new(0),
            version: AtomicU32::new(0),
            host_epoch: AtomicU32::new(0),
            host_state: AtomicU32::new(KOSM_BUS_HOST_STARTING),
            active_features: AtomicU64::new(0),
            num_services: AtomicU32::new(0),
            reserved0: AtomicU32::new(0),
            _pad0: [0; 96],
            clock_seq: AtomicU32::new(0),
            clock_flags: AtomicU32::new(0),
            vtimer_offset: AtomicU64::new(0),
            host_counter: AtomicU64::new(0),
            counter_frequency: AtomicU64::new(0),
            host_wall_ns: AtomicU64::new(0),
            _pad1: [0; 88],
            host_pressure_level: AtomicU32::new(KOSM_BUS_PRESSURE_NORMAL),
            memctrl_flags: AtomicU32::new(0),
            host_available_bytes: AtomicU64::new(0),
            guest_target_bytes: AtomicU64::new(0),
            hostmem_used_bytes: AtomicU64::new(0),
            _pad2: [0; 96],
            service_epochs: [const { AtomicU32::new(0) }; KOSM_BUS_MAX_SERVICES as usize],
            service_states: [const { AtomicU32::new(0) }; KOSM_BUS_MAX_SERVICES as usize],
            _reserved_tail: [0; KOSM_BUS_ADMIN_PAGE_SIZE as usize - 512],
        }
    }

    /// Publishes a clock sample using the Line 1 seqlock protocol.
    ///
    /// Single-writer only (host hub). Increments `clock_seq` to odd before
    /// updating payload words and to even with release ordering once complete.
    pub fn write_clock(&self, sample: ClockSnapshot) {
        let prev = self.clock_seq.load(Ordering::Relaxed);
        let odd = (prev & !1).wrapping_add(1);
        self.clock_seq.store(odd, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        self.vtimer_offset
            .store(sample.vtimer_offset, Ordering::Relaxed);
        self.host_counter
            .store(sample.host_counter, Ordering::Relaxed);
        self.counter_frequency
            .store(sample.counter_frequency, Ordering::Relaxed);
        self.host_wall_ns
            .store(sample.host_wall_ns, Ordering::Relaxed);
        self.clock_seq
            .store(odd.wrapping_add(1), Ordering::Release);
    }

    /// Attempts up to `max_retries` times to read a consistent clock sample
    /// from the Line 1 seqlock. Returns `None` if no sample has been published
    /// (`clock_seq == 0`) or retries are exhausted while a writer is active.
    #[must_use]
    pub fn read_clock(&self, max_retries: u32) -> Option<ClockSnapshot> {
        for _ in 0..max_retries {
            let s1 = self.clock_seq.load(Ordering::Acquire);
            if s1 == 0 || (s1 & 1) != 0 {
                core::hint::spin_loop();
                continue;
            }
            let vtimer_offset = self.vtimer_offset.load(Ordering::Relaxed);
            let host_counter = self.host_counter.load(Ordering::Relaxed);
            let counter_frequency = self.counter_frequency.load(Ordering::Relaxed);
            let host_wall_ns = self.host_wall_ns.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            let s2 = self.clock_seq.load(Ordering::Relaxed);
            if s1 == s2 {
                return Some(ClockSnapshot {
                    vtimer_offset,
                    host_counter,
                    counter_frequency,
                    host_wall_ns,
                });
            }
            core::hint::spin_loop();
        }
        None
    }
}

// ---------------------------------------------------------------------------
// Safe Bounds, Ring Geometry, and BAR 4 Layout Validation
// ---------------------------------------------------------------------------

/// Validates a `(offset, len)` byte range inside a slice of `slice_size` bytes
/// without integer overflow, returning `Some(start..end)` iff `start <= end <= slice_size`.
#[must_use]
pub fn validate_slice_range(offset: u32, len: u32, slice_size: usize) -> Option<Range<usize>> {
    let start = usize::try_from(offset).ok()?;
    let length = usize::try_from(len).ok()?;
    let end = start.checked_add(length)?;
    if end <= slice_size {
        Some(start..end)
    } else {
        None
    }
}

/// Snapshot of Line 0 of `KosmRingHdr` for TOCTOU-free validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RingGeometry {
    pub magic: u32,
    pub version: u32,
    pub service_id: u32,
    pub queue_id: u32,
    pub capacity: u32,
    pub entry_size: u32,
    pub desc_offset: u32,
    pub data_offset: u32,
    pub data_size: u32,
    pub flags: u32,
    pub msix_vector: u32,
    pub doorbell_offset: u32,
    pub region_size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RingGeometryError {
    BadMagic,
    UnsupportedVersion,
    ServiceIdOutOfRange,
    QueueIdOutOfRange,
    InvalidCapacity,
    InvalidEntrySize,
    InvalidDescOffset,
    DescArrayOverflow,
    DescArrayOutOfBounds,
    InvalidDataOffset,
    DataArenaOverflow,
    DataArenaOutOfBounds,
    DescDataOverlap,
    RegionTooSmall,
    MsixVectorOutOfRange,
}

impl fmt::Display for RingGeometryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::BadMagic => "ring header magic mismatch",
            Self::UnsupportedVersion => "unsupported ring header version",
            Self::ServiceIdOutOfRange => "service_id out of range",
            Self::QueueIdOutOfRange => "queue_id out of range",
            Self::InvalidCapacity => "capacity must be power-of-two within [2, 65536]",
            Self::InvalidEntrySize => "entry_size must be 8-byte aligned within [8, 16384]",
            Self::InvalidDescOffset => "desc_offset must be >= 512 and 8-byte aligned",
            Self::DescArrayOverflow => "descriptor array size overflow",
            Self::DescArrayOutOfBounds => "descriptor array exceeds region_size",
            Self::InvalidDataOffset => "data_offset overlaps ring header",
            Self::DataArenaOverflow => "data arena end overflow",
            Self::DataArenaOutOfBounds => "data arena exceeds region_size",
            Self::DescDataOverlap => "descriptor array and data arena overlap",
            Self::RegionTooSmall => "region_size smaller than ring header",
            Self::MsixVectorOutOfRange => "msix_vector out of range",
        };
        f.write_str(msg)
    }
}

impl core::error::Error for RingGeometryError {}

impl RingGeometry {
    /// Validates ring geometry invariants against integer overflows,
    /// out-of-bounds offsets, and header/descriptor/data overlaps.
    pub const fn validate(&self) -> Result<(), RingGeometryError> {
        let hdr_size = size_of::<KosmRingHdr>() as u64;
        if self.magic != KOSM_BUS_RING_MAGIC {
            return Err(RingGeometryError::BadMagic);
        }
        if self.version != KOSM_BUS_RING_VERSION {
            return Err(RingGeometryError::UnsupportedVersion);
        }
        if self.service_id >= KOSM_BUS_MAX_SERVICES {
            return Err(RingGeometryError::ServiceIdOutOfRange);
        }
        if self.queue_id >= KOSM_BUS_MAX_QUEUES_PER_SVC {
            return Err(RingGeometryError::QueueIdOutOfRange);
        }
        if self.capacity < KOSM_BUS_RING_MIN_CAPACITY
            || self.capacity > KOSM_BUS_RING_MAX_CAPACITY
            || !self.capacity.is_power_of_two()
        {
            return Err(RingGeometryError::InvalidCapacity);
        }
        if self.entry_size < 8
            || self.entry_size > KOSM_BUS_PAGE_SIZE
            || !self.entry_size.is_multiple_of(8)
        {
            return Err(RingGeometryError::InvalidEntrySize);
        }
        if self.region_size < hdr_size {
            return Err(RingGeometryError::RegionTooSmall);
        }
        if (self.desc_offset as u64) < hdr_size || !self.desc_offset.is_multiple_of(8) {
            return Err(RingGeometryError::InvalidDescOffset);
        }

        let Some(desc_bytes) = (self.capacity as u64).checked_mul(self.entry_size as u64) else {
            return Err(RingGeometryError::DescArrayOverflow);
        };
        let Some(desc_end) = (self.desc_offset as u64).checked_add(desc_bytes) else {
            return Err(RingGeometryError::DescArrayOverflow);
        };
        if desc_end > self.region_size {
            return Err(RingGeometryError::DescArrayOutOfBounds);
        }

        if self.data_size > 0 {
            if (self.data_offset as u64) < hdr_size {
                return Err(RingGeometryError::InvalidDataOffset);
            }
            let Some(data_end) = (self.data_offset as u64).checked_add(self.data_size as u64) else {
                return Err(RingGeometryError::DataArenaOverflow);
            };
            if data_end > self.region_size {
                return Err(RingGeometryError::DataArenaOutOfBounds);
            }
            let desc_start = self.desc_offset as u64;
            let data_start = self.data_offset as u64;
            if data_start < desc_end && desc_start < data_end {
                return Err(RingGeometryError::DescDataOverlap);
            }
        }

        if self.msix_vector != KOSM_BUS_MSIX_NONE && self.msix_vector >= KOSM_BUS_MSIX_VECTORS_MAX {
            return Err(RingGeometryError::MsixVectorOutOfRange);
        }

        Ok(())
    }

    /// Validates geometry and verifies that `region_size <= slice_size`.
    pub const fn validate_in_slice(&self, slice_size: u64) -> Result<(), RingGeometryError> {
        if let Err(err) = self.validate() {
            return Err(err);
        }
        if self.region_size > slice_size {
            return Err(RingGeometryError::DescArrayOutOfBounds);
        }
        Ok(())
    }

    /// Validates geometry and requires standard 32-byte `KosmDesc` entries.
    pub const fn validate_standard_desc(&self) -> Result<(), RingGeometryError> {
        if let Err(err) = self.validate() {
            return Err(err);
        }
        if self.entry_size != size_of::<KosmDesc>() as u32 {
            return Err(RingGeometryError::InvalidEntrySize);
        }
        Ok(())
    }

    /// Validates byte-stream SPSC ring geometry (`entry_size == 1`,
    /// `capacity == data_size`, power-of-two `data_size`, 16 KiB-aligned
    /// `data_offset >= 512`, `data_offset + data_size <= region_size`).
    pub const fn validate_byte_stream(&self) -> Result<(), RingGeometryError> {
        let hdr_size = size_of::<KosmRingHdr>() as u64;
        if self.magic != KOSM_BUS_RING_MAGIC {
            return Err(RingGeometryError::BadMagic);
        }
        if self.version != KOSM_BUS_RING_VERSION {
            return Err(RingGeometryError::UnsupportedVersion);
        }
        if self.service_id >= KOSM_BUS_MAX_SERVICES {
            return Err(RingGeometryError::ServiceIdOutOfRange);
        }
        if self.queue_id >= KOSM_BUS_MAX_QUEUES_PER_SVC {
            return Err(RingGeometryError::QueueIdOutOfRange);
        }
        if self.entry_size != KOSM_STREAM_RING_ENTRY_SIZE {
            return Err(RingGeometryError::InvalidEntrySize);
        }
        if self.data_size == 0
            || !self.data_size.is_power_of_two()
            || self.capacity != self.data_size
        {
            return Err(RingGeometryError::InvalidCapacity);
        }
        if self.region_size < hdr_size {
            return Err(RingGeometryError::RegionTooSmall);
        }
        if (self.data_offset as u64) < hdr_size
            || !self.data_offset.is_multiple_of(KOSM_BUS_PAGE_SIZE)
        {
            return Err(RingGeometryError::InvalidDataOffset);
        }
        if self.desc_offset != 0 && self.desc_offset != self.data_offset {
            return Err(RingGeometryError::InvalidDescOffset);
        }
        let Some(data_end) = (self.data_offset as u64).checked_add(self.data_size as u64) else {
            return Err(RingGeometryError::DataArenaOverflow);
        };
        if data_end > self.region_size {
            return Err(RingGeometryError::DataArenaOutOfBounds);
        }
        if self.msix_vector != KOSM_BUS_MSIX_NONE && self.msix_vector >= KOSM_BUS_MSIX_VECTORS_MAX {
            return Err(RingGeometryError::MsixVectorOutOfRange);
        }
        Ok(())
    }

    /// Validates byte-stream ring geometry and verifies `region_size <= slice_size`.
    pub const fn validate_byte_stream_in_slice(
        &self,
        slice_size: u64,
    ) -> Result<(), RingGeometryError> {
        if let Err(err) = self.validate_byte_stream() {
            return Err(err);
        }
        if self.region_size > slice_size {
            return Err(RingGeometryError::DataArenaOutOfBounds);
        }
        Ok(())
    }

    /// Returns the bitmask `capacity - 1` for indexing a power-of-two ring.
    #[must_use]
    pub const fn mask(&self) -> u64 {
        (self.capacity as u64).saturating_sub(1)
    }

    /// Returns the byte offset of descriptor `index` inside the ring region,
    /// wrapping modulo `capacity`.
    #[must_use]
    pub const fn desc_byte_offset(&self, index: u64) -> u64 {
        let slot = index & self.mask();
        self.desc_offset as u64 + slot * self.entry_size as u64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bar4LayoutError {
    BarSizeNotAligned,
    EmptySlice { index: usize },
    SliceNotAligned { index: usize },
    SliceOverflow { index: usize },
    SliceOutOfBounds { index: usize },
    SliceOverlap { first: usize, second: usize },
    FsSliceTooSmall { size: u64, min: u64 },
}

impl fmt::Display for Bar4LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::BarSizeNotAligned => write!(f, "BAR 4 size must be non-zero and 16 KiB aligned"),
            Self::EmptySlice { index } => write!(f, "BAR 4 slice {index} has zero size"),
            Self::SliceNotAligned { index } => {
                write!(f, "BAR 4 slice {index} offset or size is not 16 KiB aligned")
            }
            Self::SliceOverflow { index } => write!(f, "BAR 4 slice {index} offset + size overflow"),
            Self::SliceOutOfBounds { index } => write!(f, "BAR 4 slice {index} exceeds BAR 4 size"),
            Self::SliceOverlap { first, second } => {
                write!(f, "BAR 4 slices {first} and {second} overlap")
            }
            Self::FsSliceTooSmall { size, min } => {
                write!(f, "BAR 4 FS slice ({size} B) is smaller than ghfs_shm ({min} B)")
            }
        }
    }
}

impl core::error::Error for Bar4LayoutError {}

/// Validates a BAR 4 slice table:
/// - `bar4_size` is non-zero and 16 KiB aligned;
/// - every slice is non-empty, 16 KiB aligned in both offset and size, and fits inside `bar4_size`;
/// - no two slices overlap;
/// - any `KOSM_BUS_SVC_FS` slice is at least `KOSM_BUS_GHFS_SHM_MIN_SIZE` bytes
///   so the full `struct ghfs_shm` (including the lazy 8 MiB jumbo buffer) fits without truncation.
pub const fn validate_bar4_layout(
    slices: &[Bar4Slice],
    bar4_size: u64,
) -> Result<(), Bar4LayoutError> {
    let page = KOSM_BUS_PAGE_SIZE as u64;
    if bar4_size == 0 || !bar4_size.is_multiple_of(page) {
        return Err(Bar4LayoutError::BarSizeNotAligned);
    }

    let mut i = 0;
    while i < slices.len() {
        let s = slices[i];
        if s.size == 0 {
            return Err(Bar4LayoutError::EmptySlice { index: i });
        }
        if !s.offset.is_multiple_of(page) || !s.size.is_multiple_of(page) {
            return Err(Bar4LayoutError::SliceNotAligned { index: i });
        }
        let Some(end_i) = s.offset.checked_add(s.size) else {
            return Err(Bar4LayoutError::SliceOverflow { index: i });
        };
        if end_i > bar4_size {
            return Err(Bar4LayoutError::SliceOutOfBounds { index: i });
        }
        if s.service_id == KOSM_BUS_SVC_FS && s.size < KOSM_BUS_GHFS_SHM_MIN_SIZE {
            return Err(Bar4LayoutError::FsSliceTooSmall {
                size: s.size,
                min: KOSM_BUS_GHFS_SHM_MIN_SIZE,
            });
        }

        let mut j = i + 1;
        while j < slices.len() {
            let t = slices[j];
            let Some(end_j) = t.offset.checked_add(t.size) else {
                return Err(Bar4LayoutError::SliceOverflow { index: j });
            };
            if s.offset < end_j && t.offset < end_i {
                return Err(Bar4LayoutError::SliceOverlap {
                    first: i,
                    second: j,
                });
            }
            j += 1;
        }
        i += 1;
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Dekker Wake & 3-State IRQ Coalescing Atomic Helpers
// ---------------------------------------------------------------------------

/// Marks a waiter (producer or consumer) as about to sleep, issuing a full
/// memory fence so the subsequent re-check of `head`/`tail` cannot be reordered
/// before the sleep store (Dekker protocol).
#[inline]
pub fn dekker_mark_sleeping(sleeping: &AtomicU32) {
    sleeping.store(1, Ordering::Release);
    fence(Ordering::SeqCst);
}

/// Clears the sleeping flag once the waiter resumes or decides not to sleep.
#[inline]
pub fn dekker_clear_sleeping(sleeping: &AtomicU32) {
    sleeping.store(0, Ordering::Release);
}

/// Waker-side check after advancing `head`/`tail` with release ordering.
/// Issues a full memory fence and returns `true` iff the peer is marked
/// sleeping and requires a doorbell/wakeup signal.
#[inline]
#[must_use]
pub fn dekker_should_wake(sleeping: &AtomicU32) -> bool {
    fence(Ordering::SeqCst);
    sleeping.load(Ordering::Acquire) != 0
}

/// One-shot waker-side transition: atomically consumes `1 -> 0` after a full
/// fence so at most one concurrent waker issues a doorbell for a parked peer.
#[inline]
#[must_use]
pub fn dekker_try_wake(sleeping: &AtomicU32) -> bool {
    fence(Ordering::SeqCst);
    sleeping
        .compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

/// Receiver-side IRQ arm: stores `KOSM_IRQ_ARMED` followed by a full fence.
/// The receiver MUST re-check the ring's `head`/`tail` after calling this
/// before parking or returning from its drain handler.
#[inline]
pub fn irq_arm(irq_state: &AtomicU32) {
    irq_state.store(KOSM_IRQ_ARMED, Ordering::Release);
    fence(Ordering::SeqCst);
}

/// Switches a ring's IRQ state to `KOSM_IRQ_ALWAYS` (uncoalesced notifications).
#[inline]
pub fn irq_set_always(irq_state: &AtomicU32) {
    irq_state.store(KOSM_IRQ_ALWAYS, Ordering::Release);
    fence(Ordering::SeqCst);
}

/// Marks a ring's IRQ state as `KOSM_IRQ_FIRED` to suppress further interrupts
/// while the receiver is actively draining in a polling loop.
#[inline]
pub fn irq_suppress(irq_state: &AtomicU32) {
    irq_state.store(KOSM_IRQ_FIRED, Ordering::Release);
}

/// Notifier-side 3-state IRQ coalescing transition, called after publishing
/// work (`head`/`tail` release store).
///
/// - `KOSM_IRQ_ALWAYS` (0): returns `true` (always raise MSI-X).
/// - `KOSM_IRQ_ARMED` (1): atomically transitions `ARMED -> FIRED`; returns
///   `true` only for the caller that wins the CAS (coalesces concurrent/subsequent raises).
/// - `KOSM_IRQ_FIRED` (2) or any unrecognized value: returns `false`.
#[inline]
#[must_use]
pub fn irq_try_fire(irq_state: &AtomicU32) -> bool {
    fence(Ordering::SeqCst);
    match irq_state.load(Ordering::Acquire) {
        KOSM_IRQ_ALWAYS => true,
        KOSM_IRQ_ARMED => match irq_state.compare_exchange(
            KOSM_IRQ_ARMED,
            KOSM_IRQ_FIRED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) | Err(KOSM_IRQ_ALWAYS) => true,
            Err(_) => false,
        },
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Compile-Time ABI Assertions (Mirroring Every C _Static_assert)
// ---------------------------------------------------------------------------

const _: () = {
    // KosmSvcDesc (64 B)
    assert!(size_of::<KosmSvcDesc>() == 64);
    assert!(align_of::<KosmSvcDesc>() == 8);
    assert!(offset_of!(KosmSvcDesc, service_id) == 0);
    assert!(offset_of!(KosmSvcDesc, version) == 4);
    assert!(offset_of!(KosmSvcDesc, flags) == 8);
    assert!(offset_of!(KosmSvcDesc, state) == 12);
    assert!(offset_of!(KosmSvcDesc, num_queues) == 16);
    assert!(offset_of!(KosmSvcDesc, msix_base) == 18);
    assert!(offset_of!(KosmSvcDesc, msix_count) == 20);
    assert!(offset_of!(KosmSvcDesc, doorbell_page) == 22);
    assert!(offset_of!(KosmSvcDesc, shm_offset) == 24);
    assert!(offset_of!(KosmSvcDesc, shm_size) == 32);
    assert!(offset_of!(KosmSvcDesc, features) == 40);
    assert!(offset_of!(KosmSvcDesc, epoch) == 48);
    assert!(offset_of!(KosmSvcDesc, doorbell_stride) == 52);
    assert!(offset_of!(KosmSvcDesc, max_ring_entries) == 56);
    assert!(offset_of!(KosmSvcDesc, reserved) == 60);

    // KosmRingHdr (512 B, 4 x 128 B cache lines)
    assert!(size_of::<KosmRingHdr>() == 512);
    assert!(size_of::<KosmRingHdr>() == 4 * KOSM_BUS_CACHE_LINE as usize);
    assert!(align_of::<KosmRingHdr>() == 8);
    assert!(offset_of!(KosmRingHdr, magic) == 0);
    assert!(offset_of!(KosmRingHdr, region_size) == 48);
    assert!(offset_of!(KosmRingHdr, head) == 128);
    assert!(offset_of!(KosmRingHdr, prod_sleeping) == 136);
    assert!(offset_of!(KosmRingHdr, prod_epoch) == 140);
    assert!(offset_of!(KosmRingHdr, prod_kicks) == 144);
    assert!(offset_of!(KosmRingHdr, prod_full) == 152);
    assert!(offset_of!(KosmRingHdr, tail) == 256);
    assert!(offset_of!(KosmRingHdr, cons_sleeping) == 264);
    assert!(offset_of!(KosmRingHdr, irq_state) == 268);
    assert!(offset_of!(KosmRingHdr, epoch) == 272);
    assert!(offset_of!(KosmRingHdr, cons_flags) == 276);
    assert!(offset_of!(KosmRingHdr, cons_irqs) == 280);
    assert!(offset_of!(KosmRingHdr, cons_batches) == 288);
    assert!(offset_of!(KosmRingHdr, svc_state) == 384);

    // KosmDesc (32 B)
    assert!(size_of::<KosmDesc>() == 32);
    assert!(align_of::<KosmDesc>() == 8);
    assert!(offset_of!(KosmDesc, cookie) == 0);
    assert!(offset_of!(KosmDesc, offset) == 8);
    assert!(offset_of!(KosmDesc, len) == 12);
    assert!(offset_of!(KosmDesc, opcode) == 16);
    assert!(offset_of!(KosmDesc, flags) == 18);
    assert!(offset_of!(KosmDesc, status_or_aux) == 20);
    assert!(offset_of!(KosmDesc, meta) == 24);

    // KosmAdminPage (4096 B)
    assert!(size_of::<KosmAdminPage>() == KOSM_BUS_ADMIN_PAGE_SIZE as usize);
    assert!(size_of::<KosmAdminPage>() <= KOSM_BUS_PAGE_SIZE as usize);
    assert!(align_of::<KosmAdminPage>() == 8);
    assert!(offset_of!(KosmAdminPage, magic) == 0);
    assert!(offset_of!(KosmAdminPage, active_features) == 16);
    assert!(offset_of!(KosmAdminPage, clock_seq) == 128);
    assert!(offset_of!(KosmAdminPage, vtimer_offset) == 136);
    assert!(offset_of!(KosmAdminPage, host_counter) == 144);
    assert!(offset_of!(KosmAdminPage, counter_frequency) == 152);
    assert!(offset_of!(KosmAdminPage, host_wall_ns) == 160);
    assert!(offset_of!(KosmAdminPage, host_pressure_level) == 256);
    assert!(offset_of!(KosmAdminPage, service_epochs) == 384);
    assert!(offset_of!(KosmAdminPage, service_states) == 448);
    assert!(offset_of!(KosmAdminPage, _reserved_tail) == 512);

    // BAR 0 layout invariants
    assert!(
        KOSM_BUS_REG_SVC_DIR_BASE + KOSM_BUS_MAX_SERVICES * size_of::<KosmSvcDesc>() as u32
            == KOSM_BUS_REG_SVC_DIR_END
    );
    assert!(KOSM_BUS_REG_SVC_DIR_END <= KOSM_BUS_PAGE_SIZE);
    assert!(
        KOSM_BUS_DOORBELL_BASE + KOSM_BUS_MAX_SERVICES * KOSM_BUS_PAGE_SIZE
            == KOSM_BUS_DOORBELL_END
    );
    assert!(KOSM_BUS_DOORBELL_END == KOSM_BUS_MSIX_TABLE_OFFSET);
    assert!(KOSM_BUS_MSIX_TABLE_OFFSET + KOSM_BUS_PAGE_SIZE == KOSM_BUS_MSIX_PBA_OFFSET);
    assert!(KOSM_BUS_MSIX_PBA_OFFSET + KOSM_BUS_PAGE_SIZE <= KOSM_BUS_BAR0_SIZE);
    assert!(KOSM_BUS_BAR0_PAGES * KOSM_BUS_PAGE_SIZE == KOSM_BUS_BAR0_SIZE);

    // BAR 4 layout invariants
    assert!(KOSM_BUS_BAR4_INPUT_OFFSET + KOSM_BUS_BAR4_INPUT_SIZE == KOSM_BUS_BAR4_FS_OFFSET);
    assert!(KOSM_BUS_BAR4_FS_OFFSET + KOSM_BUS_BAR4_FS_SIZE == KOSM_BUS_BAR4_VDEC_OFFSET);
    assert!(KOSM_BUS_BAR4_VDEC_OFFSET + KOSM_BUS_BAR4_VDEC_SIZE == KOSM_BUS_BAR4_STREAM_OFFSET);
    assert!(KOSM_BUS_BAR4_STREAM_OFFSET + KOSM_BUS_BAR4_STREAM_SIZE == KOSM_BUS_BAR4_NET_OFFSET);
    assert!(KOSM_BUS_BAR4_NET_OFFSET + KOSM_BUS_BAR4_NET_SIZE == KOSM_BUS_BAR4_AUDIO_OFFSET);
    assert!(KOSM_BUS_BAR4_AUDIO_OFFSET + KOSM_BUS_BAR4_AUDIO_SIZE == KOSM_BUS_BAR4_ADMIN_OFFSET);
    assert!(KOSM_BUS_BAR4_ADMIN_OFFSET + KOSM_BUS_BAR4_ADMIN_SIZE == KOSM_BUS_BAR4_USED_SIZE);
    assert!(KOSM_BUS_BAR4_USED_SIZE <= KOSM_BUS_BAR4_DEFAULT_SIZE);
    assert!(KOSM_BUS_BAR4_FS_SIZE >= KOSM_BUS_GHFS_SHM_MIN_SIZE);
    assert!(validate_bar4_layout(&DEFAULT_BAR4_SLICES, KOSM_BUS_BAR4_DEFAULT_SIZE).is_ok());

    // MSI-X 0..31 partition invariants
    assert!(KOSM_BUS_MSIX_ADMIN + 1 == KOSM_BUS_MSIX_GPU_BASE);
    assert!(KOSM_BUS_MSIX_GPU_BASE + KOSM_BUS_MSIX_GPU_COUNT == KOSM_BUS_MSIX_INPUT_BASE);
    assert!(KOSM_BUS_MSIX_INPUT_BASE + KOSM_BUS_MSIX_INPUT_COUNT == KOSM_BUS_MSIX_FS_BASE);
    assert!(
        KOSM_BUS_MSIX_FS_FSEVENTS >= KOSM_BUS_MSIX_FS_BASE
            && KOSM_BUS_MSIX_FS_FSEVENTS < KOSM_BUS_MSIX_FS_BASE + KOSM_BUS_MSIX_FS_COUNT
    );
    assert!(KOSM_BUS_MSIX_FS_BASE + KOSM_BUS_MSIX_FS_COUNT == KOSM_BUS_MSIX_STREAM_BASE);
    assert!(KOSM_BUS_MSIX_STREAM_BASE + KOSM_BUS_MSIX_STREAM_COUNT == KOSM_BUS_MSIX_NET_BASE);
    assert!(KOSM_BUS_MSIX_NET_RX_BASE == KOSM_BUS_MSIX_NET_BASE);
    assert!(KOSM_BUS_MSIX_NET_RX_BASE + KOSM_BUS_MSIX_NET_RX_COUNT == KOSM_BUS_MSIX_NET_TX_BASE);
    assert!(
        KOSM_BUS_MSIX_NET_RX_COUNT + KOSM_BUS_MSIX_NET_TX_COUNT == KOSM_BUS_MSIX_NET_COUNT
    );
    assert!(KOSM_BUS_MSIX_NET_BASE + KOSM_BUS_MSIX_NET_COUNT == KOSM_BUS_MSIX_AUDIO_BASE);
    assert!(KOSM_BUS_MSIX_AUDIO_BASE + KOSM_BUS_MSIX_AUDIO_COUNT == KOSM_BUS_MSIX_MEMCTRL);
    assert!(KOSM_BUS_MSIX_MEMCTRL + 1 == KOSM_BUS_MSIX_RESERVE_BASE);
    assert!(
        KOSM_BUS_MSIX_RESERVE_BASE + KOSM_BUS_MSIX_RESERVE_COUNT
            == KOSM_BUS_MSIX_VECTORS_DEFAULT as u16
    );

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
    assert!(KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_AGENT_TX_DATA_SIZE == KOSM_STREAM_AGENT_TX_REGION_SIZE);
    assert!(KOSM_STREAM_AGENT_TX_OFFSET + KOSM_STREAM_AGENT_TX_REGION_SIZE == KOSM_STREAM_AGENT_RX_OFFSET);
    assert!(KOSM_STREAM_AGENT_RX_DATA_SIZE.is_power_of_two());
    assert!(KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_AGENT_RX_DATA_SIZE == KOSM_STREAM_AGENT_RX_REGION_SIZE);
    assert!(KOSM_STREAM_AGENT_RX_OFFSET + KOSM_STREAM_AGENT_RX_REGION_SIZE == KOSM_STREAM_CLIPBOARD_TX_OFFSET);

    assert!(KOSM_STREAM_CLIPBOARD_TX_OFFSET.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_STREAM_CLIPBOARD_TX_DATA_SIZE.is_power_of_two());
    assert!(KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_CLIPBOARD_TX_DATA_SIZE == KOSM_STREAM_CLIPBOARD_TX_REGION_SIZE);
    assert!(KOSM_STREAM_CLIPBOARD_TX_OFFSET + KOSM_STREAM_CLIPBOARD_TX_REGION_SIZE == KOSM_STREAM_CLIPBOARD_RX_OFFSET);
    assert!(KOSM_STREAM_CLIPBOARD_RX_DATA_SIZE.is_power_of_two());
    assert!(KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_CLIPBOARD_RX_DATA_SIZE == KOSM_STREAM_CLIPBOARD_RX_REGION_SIZE);
    assert!(KOSM_STREAM_CLIPBOARD_RX_OFFSET + KOSM_STREAM_CLIPBOARD_RX_REGION_SIZE == KOSM_STREAM_DROP_TX_OFFSET);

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

    // Service 3 (FS) structs & BAR 4 sub-layout invariants
    assert!(size_of::<KosmFsCtrlHeader>() == 256);
    assert!(align_of::<KosmFsCtrlHeader>() == 8);
    assert!(offset_of!(KosmFsCtrlHeader, magic) == 0);
    assert!(offset_of!(KosmFsCtrlHeader, version) == 4);
    assert!(offset_of!(KosmFsCtrlHeader, flags) == 8);
    assert!(offset_of!(KosmFsCtrlHeader, cache_ms) == 12);
    assert!(offset_of!(KosmFsCtrlHeader, max_read) == 16);
    assert!(offset_of!(KosmFsCtrlHeader, max_write) == 20);
    assert!(offset_of!(KosmFsCtrlHeader, depth) == 24);
    assert!(offset_of!(KosmFsCtrlHeader, _pad0) == 28);
    assert!(offset_of!(KosmFsCtrlHeader, fsd_epoch) == 32);
    assert!(offset_of!(KosmFsCtrlHeader, host_restarts) == 40);
    assert!(offset_of!(KosmFsCtrlHeader, req_ring_off) == 48);
    assert!(offset_of!(KosmFsCtrlHeader, rep_ring_off) == 52);
    assert!(offset_of!(KosmFsCtrlHeader, notify_ring_off) == 56);
    assert!(offset_of!(KosmFsCtrlHeader, slots_off) == 60);
    assert!(offset_of!(KosmFsCtrlHeader, jumbo_off) == 64);
    assert!(offset_of!(KosmFsCtrlHeader, notify_bufs_off) == 68);
    assert!(offset_of!(KosmFsCtrlHeader, tag) == 72);
    assert!(offset_of!(KosmFsCtrlHeader, _reserved) == 104);

    assert!(size_of::<KosmFsReqDesc>() == 32);
    assert!(align_of::<KosmFsReqDesc>() == 8);
    assert!(offset_of!(KosmFsReqDesc, token) == 0);
    assert!(offset_of!(KosmFsReqDesc, len) == 8);
    assert!(offset_of!(KosmFsReqDesc, aux) == 12);
    assert!(offset_of!(KosmFsReqDesc, slot) == 16);
    assert!(offset_of!(KosmFsReqDesc, flags) == 18);
    assert!(offset_of!(KosmFsReqDesc, _pad) == 20);
    assert!(offset_of!(KosmFsReqDesc, _reserved) == 24);

    assert!(size_of::<KosmFsRepDesc>() == 32);
    assert!(align_of::<KosmFsRepDesc>() == 8);
    assert!(offset_of!(KosmFsRepDesc, token) == 0);
    assert!(offset_of!(KosmFsRepDesc, len) == 8);
    assert!(offset_of!(KosmFsRepDesc, error) == 12);
    assert!(offset_of!(KosmFsRepDesc, slot) == 16);
    assert!(offset_of!(KosmFsRepDesc, flags) == 18);
    assert!(offset_of!(KosmFsRepDesc, _pad) == 20);
    assert!(offset_of!(KosmFsRepDesc, _reserved) == 24);

    assert!(size_of::<KosmFsNotifyDesc>() == 32);
    assert!(align_of::<KosmFsNotifyDesc>() == 8);
    assert!(offset_of!(KosmFsNotifyDesc, seq) == 0);
    assert!(offset_of!(KosmFsNotifyDesc, len) == 8);
    assert!(offset_of!(KosmFsNotifyDesc, notify_code) == 12);
    assert!(offset_of!(KosmFsNotifyDesc, slot) == 16);
    assert!(offset_of!(KosmFsNotifyDesc, flags) == 18);
    assert!(offset_of!(KosmFsNotifyDesc, _pad) == 20);
    assert!(offset_of!(KosmFsNotifyDesc, _reserved) == 24);

    assert!(KOSM_FS_GHFS_SHM_SIZE as u64 == KOSM_BUS_GHFS_SHM_MIN_SIZE);
    assert!(KOSM_FS_GHFS_HDR_OFF + KOSM_BUS_PAGE_SIZE == KOSM_FS_GHFS_INVAL_PATHS_OFF);
    assert!(
        KOSM_FS_GHFS_INVAL_PATHS_OFF + KOSM_FS_INVAL_RING * KOSM_FS_INVAL_PATH_MAX
            == KOSM_FS_GHFS_NOTIFY_BUFS_OFF
    );
    assert!(
        KOSM_FS_GHFS_NOTIFY_BUFS_OFF + KOSM_FS_NOTIFY_RING * KOSM_FS_NOTIFY_BYTES
            == KOSM_FS_GHFS_SLOTS_OFF
    );
    assert!(KOSM_FS_GHFS_SLOTS_OFF + KOSM_FS_DEPTH * KOSM_FS_SLOT_BYTES == KOSM_FS_GHFS_JUMBO_OFF);
    assert!(KOSM_FS_GHFS_JUMBO_OFF + KOSM_FS_JUMBO_BYTES == KOSM_FS_GHFS_SHM_SIZE);
    assert!(KOSM_FS_GHFS_SHM_SIZE <= KOSM_FS_CTRL_OFF);
    assert!(KOSM_FS_CTRL_OFF.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_FS_REQ_RING_OFF.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_FS_REP_RING_OFF.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_FS_NOTIFY_RING_OFF.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_FS_CTRL_OFF + KOSM_BUS_PAGE_SIZE == KOSM_FS_REQ_RING_OFF);
    assert!(KOSM_FS_REQ_RING_OFF + KOSM_FS_RING_REGION_SIZE == KOSM_FS_REP_RING_OFF);
    assert!(KOSM_FS_REP_RING_OFF + KOSM_FS_RING_REGION_SIZE == KOSM_FS_NOTIFY_RING_OFF);
    assert!(
        (KOSM_FS_NOTIFY_RING_OFF as u64) + (KOSM_FS_RING_REGION_SIZE as u64)
            <= KOSM_BUS_BAR4_FS_SIZE
    );
    assert!(KOSM_FS_RING_DESC_OFF as usize == size_of::<KosmRingHdr>());
    assert!(KOSM_FS_RING_CAPACITY.is_power_of_two());
    assert!(
        KOSM_FS_RING_DESC_OFF + KOSM_FS_RING_CAPACITY * size_of::<KosmFsReqDesc>() as u32
            <= KOSM_FS_RING_REGION_SIZE
    );
    assert!(KOSM_BUS_MSIX_FS_REP == KOSM_BUS_MSIX_FS_BASE);
    assert!(KOSM_BUS_MSIX_FS_NOTIFY == KOSM_BUS_MSIX_FS_BASE + 2);

    // Service 5 (Net) structs & BAR 4 sub-layout invariants
    assert!(size_of::<KosmNetHeader>() == 256);
    assert!(align_of::<KosmNetHeader>() == 4);
    assert!(offset_of!(KosmNetHeader, magic) == 0);
    assert!(offset_of!(KosmNetHeader, version) == 4);
    assert!(offset_of!(KosmNetHeader, features) == 8);
    assert!(offset_of!(KosmNetHeader, link_state) == 12);
    assert!(offset_of!(KosmNetHeader, mtu) == 16);
    assert!(offset_of!(KosmNetHeader, num_queues) == 20);
    assert!(offset_of!(KosmNetHeader, ring_entries) == 22);
    assert!(offset_of!(KosmNetHeader, mac) == 24);
    assert!(offset_of!(KosmNetHeader, _pad0) == 30);
    assert!(offset_of!(KosmNetHeader, tx_ring_off) == 32);
    assert!(offset_of!(KosmNetHeader, rx_ring_off) == 48);
    assert!(offset_of!(KosmNetHeader, tx_arena_off) == 64);
    assert!(offset_of!(KosmNetHeader, rx_arena_off) == 80);
    assert!(offset_of!(KosmNetHeader, tx_arena_size) == 96);
    assert!(offset_of!(KosmNetHeader, rx_arena_size) == 100);
    assert!(offset_of!(KosmNetHeader, guest_ipv4) == 104);
    assert!(offset_of!(KosmNetHeader, gw_ipv4) == 108);
    assert!(offset_of!(KosmNetHeader, dns_ipv4) == 112);
    assert!(offset_of!(KosmNetHeader, mask_ipv4) == 116);
    assert!(offset_of!(KosmNetHeader, _reserved) == 120);

    assert!(size_of::<KosmNetRingCtrl>() == 128);
    assert!(size_of::<KosmNetRingCtrl>() == KOSM_BUS_CACHE_LINE as usize);
    assert!(align_of::<KosmNetRingCtrl>() == 8);
    assert!(offset_of!(KosmNetRingCtrl, arena_tail) == 0);
    assert!(offset_of!(KosmNetRingCtrl, _pad0) == 4);
    assert!(offset_of!(KosmNetRingCtrl, packets) == 8);
    assert!(offset_of!(KosmNetRingCtrl, bytes) == 16);
    assert!(offset_of!(KosmNetRingCtrl, drops) == 24);
    assert!(offset_of!(KosmNetRingCtrl, _reserved) == 32);

    assert!(size_of::<KosmNetDesc>() == 32);
    assert!(align_of::<KosmNetDesc>() == 8);
    assert!(offset_of!(KosmNetDesc, data_off) == 0);
    assert!(offset_of!(KosmNetDesc, data_len) == 4);
    assert!(offset_of!(KosmNetDesc, arena_next) == 8);
    assert!(offset_of!(KosmNetDesc, flags) == 12);
    assert!(offset_of!(KosmNetDesc, hdr_len) == 14);
    assert!(offset_of!(KosmNetDesc, csum_start) == 16);
    assert!(offset_of!(KosmNetDesc, csum_offset) == 18);
    assert!(offset_of!(KosmNetDesc, gso_size) == 20);
    assert!(offset_of!(KosmNetDesc, _pad) == 22);
    assert!(offset_of!(KosmNetDesc, _reserved) == 24);

    assert!(KOSM_NET_HDR_OFF + KOSM_BUS_PAGE_SIZE == KOSM_NET_RINGS_BASE_OFF);
    assert!(
        KOSM_NET_RINGS_BASE_OFF + KOSM_NET_MAX_DOORBELL_QUEUES * KOSM_NET_RING_REGION_SIZE
            == KOSM_NET_ARENAS_BASE_OFF
    );
    assert!(KOSM_NET_RING_CTRL_OFF as usize == size_of::<KosmRingHdr>());
    assert!(
        KOSM_NET_RING_DESC_OFF as usize
            == KOSM_NET_RING_CTRL_OFF as usize + size_of::<KosmNetRingCtrl>()
    );
    assert!(KOSM_NET_RING_ENTRIES.is_power_of_two());
    assert!(
        KOSM_NET_RING_DESC_OFF + (KOSM_NET_RING_ENTRIES as u32) * size_of::<KosmNetDesc>() as u32
            <= KOSM_NET_RING_REGION_SIZE
    );
    assert!(KOSM_NET_ARENAS_BASE_OFF.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_NET_ARENA_SIZE_1Q.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_NET_ARENA_SIZE_2Q.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_NET_ARENA_SIZE_3Q.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_NET_ARENA_SIZE_4Q.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(2 * KOSM_NET_ARENA_SIZE_1Q == KOSM_NET_ARENAS_TOTAL_SIZE);
    assert!(4 * KOSM_NET_ARENA_SIZE_2Q == KOSM_NET_ARENAS_TOTAL_SIZE);
    assert!(6 * KOSM_NET_ARENA_SIZE_3Q == KOSM_NET_ARENAS_TOTAL_SIZE);
    assert!(8 * KOSM_NET_ARENA_SIZE_4Q == KOSM_NET_ARENAS_TOTAL_SIZE);
    assert!(
        (KOSM_NET_ARENAS_BASE_OFF as u64) + (KOSM_NET_ARENAS_TOTAL_SIZE as u64)
            <= KOSM_BUS_BAR4_NET_SIZE
    );

    // Service 6 (Audio) structs & BAR 4 sub-layout invariants
    assert!(size_of::<KosmAudioHeader>() == 256);
    assert!(align_of::<KosmAudioHeader>() == 8);
    assert!(offset_of!(KosmAudioHeader, magic) == 0);
    assert!(offset_of!(KosmAudioHeader, version) == 4);
    assert!(offset_of!(KosmAudioHeader, capabilities) == 8);
    assert!(offset_of!(KosmAudioHeader, playback_rate) == 12);
    assert!(offset_of!(KosmAudioHeader, playback_channels) == 16);
    assert!(offset_of!(KosmAudioHeader, playback_format) == 18);
    assert!(offset_of!(KosmAudioHeader, playback_period_frames) == 20);
    assert!(offset_of!(KosmAudioHeader, capture_rate) == 24);
    assert!(offset_of!(KosmAudioHeader, capture_channels) == 28);
    assert!(offset_of!(KosmAudioHeader, capture_format) == 30);
    assert!(offset_of!(KosmAudioHeader, capture_period_frames) == 32);
    assert!(offset_of!(KosmAudioHeader, mixer_volume) == 36);
    assert!(offset_of!(KosmAudioHeader, mixer_muted) == 40);
    assert!(offset_of!(KosmAudioHeader, playback_active) == 44);
    assert!(offset_of!(KosmAudioHeader, capture_active) == 48);
    assert!(offset_of!(KosmAudioHeader, host_playback_running) == 52);
    assert!(offset_of!(KosmAudioHeader, host_capture_running) == 56);
    assert!(offset_of!(KosmAudioHeader, playback_ring_off) == 60);
    assert!(offset_of!(KosmAudioHeader, playback_ring_cap) == 64);
    assert!(offset_of!(KosmAudioHeader, capture_ring_off) == 68);
    assert!(offset_of!(KosmAudioHeader, capture_ring_cap) == 72);
    assert!(offset_of!(KosmAudioHeader, _pad0) == 76);
    assert!(offset_of!(KosmAudioHeader, playback_frames_consumed) == 80);
    assert!(offset_of!(KosmAudioHeader, playback_underruns) == 88);
    assert!(offset_of!(KosmAudioHeader, capture_frames_produced) == 96);
    assert!(offset_of!(KosmAudioHeader, capture_overruns) == 104);
    assert!(offset_of!(KosmAudioHeader, _reserved) == 112);

    assert!(KOSM_AUDIO_HDR_OFF + KOSM_BUS_PAGE_SIZE <= KOSM_AUDIO_PLAYBACK_RING_OFF);
    assert!(KOSM_AUDIO_PLAYBACK_RING_OFF.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_AUDIO_CAPTURE_RING_OFF.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_AUDIO_RING_DATA_OFF as usize >= size_of::<KosmRingHdr>());
    assert!(KOSM_AUDIO_RING_DATA_OFF.is_multiple_of(KOSM_BUS_PAGE_SIZE));
    assert!(KOSM_AUDIO_PLAYBACK_RING_CAP.is_power_of_two());
    assert!(KOSM_AUDIO_CAPTURE_RING_CAP.is_power_of_two());
    assert!(KOSM_AUDIO_RING_DATA_OFF + KOSM_AUDIO_PLAYBACK_RING_CAP == KOSM_AUDIO_PLAYBACK_REGION_SIZE);
    assert!(KOSM_AUDIO_RING_DATA_OFF + KOSM_AUDIO_CAPTURE_RING_CAP == KOSM_AUDIO_CAPTURE_REGION_SIZE);
    assert!(KOSM_AUDIO_PLAYBACK_RING_OFF + KOSM_AUDIO_PLAYBACK_REGION_SIZE <= KOSM_AUDIO_CAPTURE_RING_OFF);
    assert!(
        (KOSM_AUDIO_CAPTURE_RING_OFF as u64) + (KOSM_AUDIO_CAPTURE_REGION_SIZE as u64)
            <= KOSM_BUS_BAR4_AUDIO_SIZE
    );
    assert!(KOSM_BUS_MSIX_AUDIO_PLAYBACK == KOSM_BUS_MSIX_AUDIO_BASE);
    assert!(KOSM_BUS_MSIX_AUDIO_CAPTURE == KOSM_BUS_MSIX_AUDIO_BASE + 1);
};

// ---------------------------------------------------------------------------
// Tests (including clang C11 header ABI parity verification)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::format;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::string::String;
    use std::sync::atomic::AtomicU64;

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
        assert_eq!(
            validate_slice_range(u32::MAX, u32::MAX, KOSM_BUS_BAR4_DEFAULT_SIZE as usize),
            None
        );
        #[cfg(target_pointer_width = "64")]
        assert_eq!(
            validate_slice_range(0xffff_f000, 0x1000, 0x1_0000_0000),
            Some(0xffff_f000..0x1_0000_0000)
        );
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
        assert_eq!(
            g.validate_in_slice(g.region_size - 1),
            Err(RingGeometryError::DescArrayOutOfBounds)
        );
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
        assert_eq!(
            bad.validate_standard_desc(),
            Err(RingGeometryError::InvalidEntrySize)
        );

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
        assert_eq!(
            validate_bar4_layout(&DEFAULT_BAR4_SLICES, KOSM_BUS_BAR4_DEFAULT_SIZE),
            Ok(())
        );

        // Exact ghfs_shm calculation matching qemu/mac/virtiofs/wire.h:
        // 16 KiB header + 64 * 1024 inval_paths + 64 * 512 notify_bufs
        // + 32 * (528 * 1024) slots + (128 * 64 * 1024 + 16 KiB) jumbo
        let ghfs_shm_bytes: u64 = 16 * 1024
            + 64 * 1024
            + 64 * 512
            + 32 * (528 * 1024)
            + (128 * 64 * 1024 + 16 * 1024);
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
            Bar4Slice {
                name: "a",
                service_id: KOSM_BUS_SVC_INPUT,
                offset: 0,
                size: 32_768,
                isolated_fd: false,
            },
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
            Err(Bar4LayoutError::SliceOverlap {
                first: 0,
                second: 1,
            })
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
            Err(Bar4LayoutError::FsSliceTooSmall {
                size: 0x0180_0000,
                min: KOSM_BUS_GHFS_SHM_MIN_SIZE,
            })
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
        assert_eq!(
            PressureLevel::from_raw(KOSM_BUS_PRESSURE_CRITICAL),
            Some(PressureLevel::Critical)
        );
    }

    fn include_dir() -> PathBuf {
        if let Ok(manifest_dir) = std::env::var("CARGO_MANIFEST_DIR") {
            return PathBuf::from(manifest_dir).join("include");
        }
        Path::new(file!())
            .parent()
            .and_then(Path::parent)
            .expect("lib.rs must reside inside shared/kosm-bus-proto/src")
            .join("include")
    }

    #[test]
    fn c_header_abi_matches_rust() {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let inc = include_dir();
        assert!(
            inc.join("kosm_bus_proto.h").is_file(),
            "missing header in {}",
            inc.display()
        );

        let tag = format!(
            "kosm_bus_abi_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let tmp = std::env::temp_dir();
        let src_path = tmp.join(format!("{tag}.c"));
        let bin_path = tmp.join(format!("{tag}.bin"));

        let c_program = r#"
#include <stdalign.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include "kosm_bus_proto.h"

int main(void) {
    printf("pci=%u:%u:%u:%u:%u:%u\n",
           KOSM_BUS_PCI_VENDOR, KOSM_BUS_PCI_DEVICE, KOSM_BUS_PCI_REV,
           KOSM_BUS_PCI_SUBSYS_VENDOR, KOSM_BUS_PCI_SUBSYS_DEVICE, KOSM_BUS_PCI_CLASS);
    printf("geom=%u:%u:%u:%u:%u:%llu\n",
           KOSM_BUS_PAGE_SIZE, KOSM_BUS_CACHE_LINE, KOSM_BUS_MAX_SERVICES,
           KOSM_BUS_BAR0_SIZE, KOSM_BUS_DOORBELL_STRIDE,
           (unsigned long long)KOSM_BUS_BAR4_DEFAULT_SIZE);
    printf("bar4_fs=%llu:%llu:%llu\n",
           (unsigned long long)KOSM_BUS_BAR4_FS_OFFSET,
           (unsigned long long)KOSM_BUS_BAR4_FS_SIZE,
           (unsigned long long)KOSM_BUS_BAR4_USED_SIZE);
    printf("irq=%u:%u:%u\n", KOSM_IRQ_ALWAYS, KOSM_IRQ_ARMED, KOSM_IRQ_FIRED);

    printf("svc_desc=%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(struct kosm_svc_desc),
           alignof(struct kosm_svc_desc),
           offsetof(struct kosm_svc_desc, service_id),
           offsetof(struct kosm_svc_desc, version),
           offsetof(struct kosm_svc_desc, flags),
           offsetof(struct kosm_svc_desc, state),
           offsetof(struct kosm_svc_desc, num_queues),
           offsetof(struct kosm_svc_desc, msix_base),
           offsetof(struct kosm_svc_desc, msix_count),
           offsetof(struct kosm_svc_desc, doorbell_page),
           offsetof(struct kosm_svc_desc, shm_offset),
           offsetof(struct kosm_svc_desc, shm_size),
           offsetof(struct kosm_svc_desc, features),
           offsetof(struct kosm_svc_desc, epoch),
           offsetof(struct kosm_svc_desc, doorbell_stride),
           offsetof(struct kosm_svc_desc, max_ring_entries),
           offsetof(struct kosm_svc_desc, reserved));

    printf("ring_hdr=%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(struct kosm_ring_hdr),
           alignof(struct kosm_ring_hdr),
           offsetof(struct kosm_ring_hdr, magic),
           offsetof(struct kosm_ring_hdr, version),
           offsetof(struct kosm_ring_hdr, service_id),
           offsetof(struct kosm_ring_hdr, queue_id),
           offsetof(struct kosm_ring_hdr, capacity),
           offsetof(struct kosm_ring_hdr, entry_size),
           offsetof(struct kosm_ring_hdr, desc_offset),
           offsetof(struct kosm_ring_hdr, data_offset),
           offsetof(struct kosm_ring_hdr, data_size),
           offsetof(struct kosm_ring_hdr, flags),
           offsetof(struct kosm_ring_hdr, msix_vector),
           offsetof(struct kosm_ring_hdr, doorbell_offset),
           offsetof(struct kosm_ring_hdr, region_size),
           offsetof(struct kosm_ring_hdr, head),
           offsetof(struct kosm_ring_hdr, prod_sleeping),
           offsetof(struct kosm_ring_hdr, prod_epoch),
           offsetof(struct kosm_ring_hdr, prod_kicks),
           offsetof(struct kosm_ring_hdr, prod_full),
           offsetof(struct kosm_ring_hdr, tail),
           offsetof(struct kosm_ring_hdr, cons_sleeping),
           offsetof(struct kosm_ring_hdr, irq_state),
           offsetof(struct kosm_ring_hdr, epoch),
           offsetof(struct kosm_ring_hdr, cons_flags),
           offsetof(struct kosm_ring_hdr, cons_irqs),
           offsetof(struct kosm_ring_hdr, cons_batches),
           offsetof(struct kosm_ring_hdr, svc_state));

    printf("desc=%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(struct kosm_desc),
           alignof(struct kosm_desc),
           offsetof(struct kosm_desc, cookie),
           offsetof(struct kosm_desc, offset),
           offsetof(struct kosm_desc, len),
           offsetof(struct kosm_desc, opcode),
           offsetof(struct kosm_desc, flags),
           offsetof(struct kosm_desc, status_or_aux),
           offsetof(struct kosm_desc, meta));

    printf("admin=%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(struct kosm_admin_page),
           alignof(struct kosm_admin_page),
           offsetof(struct kosm_admin_page, magic),
           offsetof(struct kosm_admin_page, version),
           offsetof(struct kosm_admin_page, host_epoch),
           offsetof(struct kosm_admin_page, host_state),
           offsetof(struct kosm_admin_page, active_features),
           offsetof(struct kosm_admin_page, num_services),
           offsetof(struct kosm_admin_page, reserved0),
           offsetof(struct kosm_admin_page, clock_seq),
           offsetof(struct kosm_admin_page, clock_flags),
           offsetof(struct kosm_admin_page, vtimer_offset),
           offsetof(struct kosm_admin_page, host_counter),
           offsetof(struct kosm_admin_page, counter_frequency),
           offsetof(struct kosm_admin_page, host_wall_ns),
           offsetof(struct kosm_admin_page, host_pressure_level),
           offsetof(struct kosm_admin_page, memctrl_flags),
           offsetof(struct kosm_admin_page, host_available_bytes),
           offsetof(struct kosm_admin_page, guest_target_bytes),
           offsetof(struct kosm_admin_page, hostmem_used_bytes),
           offsetof(struct kosm_admin_page, service_epochs),
           offsetof(struct kosm_admin_page, service_states),
           offsetof(struct kosm_admin_page, reserved_tail),
           (size_t)KOSM_BUS_ADMIN_PAGE_SIZE);

    printf("input_slice=%u:%u:%u:%u:%u:%u:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu\n",
           KOSM_INPUT_SLICE_HDR_OFFSET,
           KOSM_INPUT_SLICE_DESC_OFFSET,
           KOSM_INPUT_SLICE_CAPACITY,
           KOSM_INPUT_SLICE_ENTRY_SIZE,
           KOSM_INPUT_SVC_STATE_ACTIVE_PTR_OFF,
           KOSM_INPUT_SVC_STATE_CAPS_OFF,
           sizeof(struct kosm_input_event),
           alignof(struct kosm_input_event),
           offsetof(struct kosm_input_event, kind),
           offsetof(struct kosm_input_event, flags),
           offsetof(struct kosm_input_event, pad),
           offsetof(struct kosm_input_event, code),
           offsetof(struct kosm_input_event, value),
           offsetof(struct kosm_input_event, seq_or_ts));

    printf("stream=%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u\n",
           KOSM_STREAM_CH_AGENT,
           KOSM_STREAM_CH_CLIPBOARD,
           KOSM_STREAM_CH_DROP,
           KOSM_STREAM_CH_VDEC,
           KOSM_STREAM_CH_APPS,
           KOSM_STREAM_CH_COUNT,
           KOSM_STREAM_RING_DATA_OFFSET,
           KOSM_STREAM_RING_ENTRY_SIZE,
           KOSM_STREAM_VDEC_TX_OFFSET,
           KOSM_STREAM_VDEC_TX_DATA_SIZE,
           KOSM_STREAM_VDEC_RX_OFFSET,
           KOSM_STREAM_VDEC_RX_DATA_SIZE,
           KOSM_STREAM_VDEC_USED_SIZE,
           KOSM_STREAM_AGENT_TX_OFFSET,
           KOSM_STREAM_AGENT_TX_DATA_SIZE,
           KOSM_STREAM_AGENT_RX_OFFSET,
           KOSM_STREAM_AGENT_RX_DATA_SIZE,
           KOSM_STREAM_CLIPBOARD_TX_OFFSET,
           KOSM_STREAM_CLIPBOARD_TX_DATA_SIZE,
           KOSM_STREAM_CLIPBOARD_RX_OFFSET,
           KOSM_STREAM_CLIPBOARD_RX_DATA_SIZE,
           KOSM_STREAM_DROP_TX_OFFSET,
           KOSM_STREAM_DROP_TX_DATA_SIZE,
           KOSM_STREAM_DROP_RX_OFFSET,
           KOSM_STREAM_DROP_RX_DATA_SIZE,
           KOSM_STREAM_APPS_TX_OFFSET,
           KOSM_STREAM_APPS_TX_DATA_SIZE,
           KOSM_STREAM_APPS_RX_OFFSET,
           KOSM_STREAM_APPS_RX_DATA_SIZE,
           KOSM_STREAM_SHM_USED_SIZE,
           KOSM_STREAM_STATE_HOST_CONN_OFF,
           KOSM_STREAM_STATE_GUEST_CONN_OFF,
           KOSM_STREAM_STATE_DIRECT_SHM_OFF);

    printf("vdec_hello=%u:%u:%u:%zu:%zu:%zu:%zu:%zu\n",
           KOSM_VDEC_SHM_MAGIC,
           KOSM_VDEC_SHM_VERSION,
           KOSM_VDEC_SHM_NUM_FDS,
           sizeof(struct kosm_vdec_shm_hello),
           alignof(struct kosm_vdec_shm_hello),
           offsetof(struct kosm_vdec_shm_hello, magic),
           offsetof(struct kosm_vdec_shm_hello, version),
           offsetof(struct kosm_vdec_shm_hello, slice_size));

    printf("fs_geom=%llu:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u\n",
           (unsigned long long)KOSM_FS_GHFS_SHM_MAGIC,
           KOSM_FS_GHFS_SHM_VERSION,
           KOSM_FS_GHFS_SHM_SIZE,
           KOSM_FS_DEPTH,
           KOSM_FS_SLOT_BYTES,
           KOSM_FS_SLOT_MAX_READ,
           KOSM_FS_JUMBO_BYTES,
           KOSM_FS_INVAL_RING,
           KOSM_FS_INVAL_PATH_MAX,
           KOSM_FS_NOTIFY_RING,
           KOSM_FS_NOTIFY_BYTES,
           KOSM_FS_GHFS_INVAL_PATHS_OFF,
           KOSM_FS_GHFS_NOTIFY_BUFS_OFF,
           KOSM_FS_GHFS_SLOTS_OFF,
           KOSM_FS_GHFS_JUMBO_OFF,
           KOSM_FS_CTRL_MAGIC,
           KOSM_FS_CTRL_OFF,
           KOSM_FS_REQ_RING_OFF,
           KOSM_FS_REP_RING_OFF,
           KOSM_FS_NOTIFY_RING_OFF,
           KOSM_FS_RING_CAPACITY,
           KOSM_FS_RING_DESC_OFF);

    printf("fs_ctrl=%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(struct kosm_fs_ctrl_header),
           alignof(struct kosm_fs_ctrl_header),
           offsetof(struct kosm_fs_ctrl_header, magic),
           offsetof(struct kosm_fs_ctrl_header, version),
           offsetof(struct kosm_fs_ctrl_header, flags),
           offsetof(struct kosm_fs_ctrl_header, cache_ms),
           offsetof(struct kosm_fs_ctrl_header, max_read),
           offsetof(struct kosm_fs_ctrl_header, max_write),
           offsetof(struct kosm_fs_ctrl_header, depth),
           offsetof(struct kosm_fs_ctrl_header, pad0),
           offsetof(struct kosm_fs_ctrl_header, fsd_epoch),
           offsetof(struct kosm_fs_ctrl_header, host_restarts),
           offsetof(struct kosm_fs_ctrl_header, req_ring_off),
           offsetof(struct kosm_fs_ctrl_header, rep_ring_off),
           offsetof(struct kosm_fs_ctrl_header, notify_ring_off),
           offsetof(struct kosm_fs_ctrl_header, slots_off),
           offsetof(struct kosm_fs_ctrl_header, jumbo_off),
           offsetof(struct kosm_fs_ctrl_header, notify_bufs_off),
           offsetof(struct kosm_fs_ctrl_header, tag),
           offsetof(struct kosm_fs_ctrl_header, reserved));

    printf("fs_descs=%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(struct kosm_fs_req_desc),
           alignof(struct kosm_fs_req_desc),
           offsetof(struct kosm_fs_req_desc, token),
           offsetof(struct kosm_fs_req_desc, len),
           offsetof(struct kosm_fs_req_desc, aux),
           offsetof(struct kosm_fs_req_desc, slot),
           offsetof(struct kosm_fs_req_desc, flags),
           offsetof(struct kosm_fs_req_desc, pad),
           offsetof(struct kosm_fs_req_desc, reserved),
           sizeof(struct kosm_fs_rep_desc),
           alignof(struct kosm_fs_rep_desc),
           offsetof(struct kosm_fs_rep_desc, token),
           offsetof(struct kosm_fs_rep_desc, len),
           offsetof(struct kosm_fs_rep_desc, error),
           offsetof(struct kosm_fs_rep_desc, slot),
           offsetof(struct kosm_fs_rep_desc, flags),
           offsetof(struct kosm_fs_rep_desc, pad),
           offsetof(struct kosm_fs_rep_desc, reserved),
           sizeof(struct kosm_fs_notify_desc),
           alignof(struct kosm_fs_notify_desc),
           offsetof(struct kosm_fs_notify_desc, seq),
           offsetof(struct kosm_fs_notify_desc, len),
           offsetof(struct kosm_fs_notify_desc, notify_code),
           offsetof(struct kosm_fs_notify_desc, slot),
           offsetof(struct kosm_fs_notify_desc, flags),
           offsetof(struct kosm_fs_notify_desc, pad),
           offsetof(struct kosm_fs_notify_desc, reserved));

    printf("net_geom=%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u\n",
           KOSM_NET_MAGIC,
           KOSM_NET_VERSION,
           KOSM_NET_MAX_QUEUES,
           KOSM_NET_DEFAULT_QUEUES,
           KOSM_NET_RING_ENTRIES,
           KOSM_NET_DEFAULT_MTU,
           KOSM_NET_RINGS_BASE_OFF,
           KOSM_NET_RING_REGION_SIZE,
           KOSM_NET_RING_CTRL_OFF,
           KOSM_NET_RING_DESC_OFF,
           KOSM_NET_ARENAS_BASE_OFF,
           KOSM_NET_ARENA_SIZE_2Q,
           KOSM_NET_ARENA_SIZE_4Q,
           KOSM_NET_DEFAULT_GUEST_IPV4,
           KOSM_NET_DEFAULT_GW_IPV4,
           KOSM_NET_DEFAULT_DNS_IPV4);

    printf("net_hdr=%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(struct kosm_net_header),
           alignof(struct kosm_net_header),
           offsetof(struct kosm_net_header, magic),
           offsetof(struct kosm_net_header, version),
           offsetof(struct kosm_net_header, features),
           offsetof(struct kosm_net_header, link_state),
           offsetof(struct kosm_net_header, mtu),
           offsetof(struct kosm_net_header, num_queues),
           offsetof(struct kosm_net_header, ring_entries),
           offsetof(struct kosm_net_header, mac),
           offsetof(struct kosm_net_header, pad0),
           offsetof(struct kosm_net_header, tx_ring_off),
           offsetof(struct kosm_net_header, rx_ring_off),
           offsetof(struct kosm_net_header, tx_arena_off),
           offsetof(struct kosm_net_header, rx_arena_off),
           offsetof(struct kosm_net_header, tx_arena_size),
           offsetof(struct kosm_net_header, rx_arena_size),
           offsetof(struct kosm_net_header, guest_ipv4),
           offsetof(struct kosm_net_header, gw_ipv4),
           offsetof(struct kosm_net_header, dns_ipv4),
           offsetof(struct kosm_net_header, mask_ipv4),
           offsetof(struct kosm_net_header, reserved));

    printf("net_ctrl=%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(struct kosm_net_ring_ctrl),
           alignof(struct kosm_net_ring_ctrl),
           offsetof(struct kosm_net_ring_ctrl, arena_tail),
           offsetof(struct kosm_net_ring_ctrl, pad0),
           offsetof(struct kosm_net_ring_ctrl, packets),
           offsetof(struct kosm_net_ring_ctrl, bytes),
           offsetof(struct kosm_net_ring_ctrl, drops),
           offsetof(struct kosm_net_ring_ctrl, reserved));

    printf("net_desc=%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(struct kosm_net_desc),
           alignof(struct kosm_net_desc),
           offsetof(struct kosm_net_desc, data_off),
           offsetof(struct kosm_net_desc, data_len),
           offsetof(struct kosm_net_desc, arena_next),
           offsetof(struct kosm_net_desc, flags),
           offsetof(struct kosm_net_desc, hdr_len),
           offsetof(struct kosm_net_desc, csum_start),
           offsetof(struct kosm_net_desc, csum_offset),
           offsetof(struct kosm_net_desc, gso_size),
           offsetof(struct kosm_net_desc, pad),
           offsetof(struct kosm_net_desc, reserved));

    printf("audio_geom=%u:%u:%u:%u:%u:%u:%u:%u:%u:%u:%u\n",
           KOSM_AUDIO_MAGIC,
           KOSM_AUDIO_VERSION,
           KOSM_AUDIO_DEFAULT_RATE,
           KOSM_AUDIO_DEFAULT_CHANNELS,
           KOSM_AUDIO_DEFAULT_PERIOD_FRAMES,
           KOSM_AUDIO_DEFAULT_VOLUME,
           KOSM_AUDIO_RING_DATA_OFF,
           KOSM_AUDIO_PLAYBACK_RING_OFF,
           KOSM_AUDIO_PLAYBACK_RING_CAP,
           KOSM_AUDIO_CAPTURE_RING_OFF,
           KOSM_AUDIO_CAPTURE_RING_CAP);

    printf("audio_hdr=%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu:%zu\n",
           sizeof(struct kosm_audio_header),
           alignof(struct kosm_audio_header),
           offsetof(struct kosm_audio_header, magic),
           offsetof(struct kosm_audio_header, version),
           offsetof(struct kosm_audio_header, capabilities),
           offsetof(struct kosm_audio_header, playback_rate),
           offsetof(struct kosm_audio_header, playback_channels),
           offsetof(struct kosm_audio_header, playback_format),
           offsetof(struct kosm_audio_header, playback_period_frames),
           offsetof(struct kosm_audio_header, capture_rate),
           offsetof(struct kosm_audio_header, capture_channels),
           offsetof(struct kosm_audio_header, capture_format),
           offsetof(struct kosm_audio_header, capture_period_frames),
           offsetof(struct kosm_audio_header, mixer_volume),
           offsetof(struct kosm_audio_header, mixer_muted),
           offsetof(struct kosm_audio_header, playback_active),
           offsetof(struct kosm_audio_header, capture_active),
           offsetof(struct kosm_audio_header, host_playback_running),
           offsetof(struct kosm_audio_header, host_capture_running),
           offsetof(struct kosm_audio_header, playback_ring_off),
           offsetof(struct kosm_audio_header, playback_ring_cap),
           offsetof(struct kosm_audio_header, capture_ring_off),
           offsetof(struct kosm_audio_header, capture_ring_cap),
           offsetof(struct kosm_audio_header, pad0),
           offsetof(struct kosm_audio_header, playback_frames_consumed),
           offsetof(struct kosm_audio_header, playback_underruns),
           offsetof(struct kosm_audio_header, capture_frames_produced),
           offsetof(struct kosm_audio_header, capture_overruns),
           offsetof(struct kosm_audio_header, reserved));
    return 0;
}
"#;

        fs::write(&src_path, c_program).expect("write temp C ABI probe");

        let compile = Command::new("/usr/bin/clang")
            .args(["-std=c11", "-Wall", "-Wextra", "-Wpedantic", "-Werror", "-I"])
            .arg(&inc)
            .arg(&src_path)
            .arg("-o")
            .arg(&bin_path)
            .output()
            .expect("invoke /usr/bin/clang");
        assert!(
            compile.status.success(),
            "clang C11 compile failed:\n{}",
            String::from_utf8_lossy(&compile.stderr)
        );

        let run = Command::new(&bin_path)
            .output()
            .expect("execute C ABI probe");
        let _ = fs::remove_file(&src_path);
        let _ = fs::remove_file(&bin_path);
        assert!(
            run.status.success(),
            "C ABI probe failed:\n{}",
            String::from_utf8_lossy(&run.stderr)
        );

        let actual = String::from_utf8(run.stdout).expect("UTF-8 probe output");
        let expected = format!(
            concat!(
                "pci={}:{}:{}:{}:{}:{}\n",
                "geom={}:{}:{}:{}:{}:{}\n",
                "bar4_fs={}:{}:{}\n",
                "irq={}:{}:{}\n",
                "svc_desc={}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
                "ring_hdr={}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
                "desc={}:{}:{}:{}:{}:{}:{}:{}:{}\n",
                "admin={}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
                "input_slice={}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
                "stream={}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
                "vdec_hello={}:{}:{}:{}:{}:{}:{}:{}\n",
                "fs_geom={}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
                "fs_ctrl={}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
                "fs_descs={}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
                "net_geom={}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
                "net_hdr={}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
                "net_ctrl={}:{}:{}:{}:{}:{}:{}:{}\n",
                "net_desc={}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
                "audio_geom={}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
                "audio_hdr={}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
            ),
            KOSM_BUS_PCI_VENDOR,
            KOSM_BUS_PCI_DEVICE,
            KOSM_BUS_PCI_REV,
            KOSM_BUS_PCI_SUBSYS_VENDOR,
            KOSM_BUS_PCI_SUBSYS_DEVICE,
            KOSM_BUS_PCI_CLASS,
            KOSM_BUS_PAGE_SIZE,
            KOSM_BUS_CACHE_LINE,
            KOSM_BUS_MAX_SERVICES,
            KOSM_BUS_BAR0_SIZE,
            KOSM_BUS_DOORBELL_STRIDE,
            KOSM_BUS_BAR4_DEFAULT_SIZE,
            KOSM_BUS_BAR4_FS_OFFSET,
            KOSM_BUS_BAR4_FS_SIZE,
            KOSM_BUS_BAR4_USED_SIZE,
            KOSM_IRQ_ALWAYS,
            KOSM_IRQ_ARMED,
            KOSM_IRQ_FIRED,
            size_of::<KosmSvcDesc>(),
            align_of::<KosmSvcDesc>(),
            offset_of!(KosmSvcDesc, service_id),
            offset_of!(KosmSvcDesc, version),
            offset_of!(KosmSvcDesc, flags),
            offset_of!(KosmSvcDesc, state),
            offset_of!(KosmSvcDesc, num_queues),
            offset_of!(KosmSvcDesc, msix_base),
            offset_of!(KosmSvcDesc, msix_count),
            offset_of!(KosmSvcDesc, doorbell_page),
            offset_of!(KosmSvcDesc, shm_offset),
            offset_of!(KosmSvcDesc, shm_size),
            offset_of!(KosmSvcDesc, features),
            offset_of!(KosmSvcDesc, epoch),
            offset_of!(KosmSvcDesc, doorbell_stride),
            offset_of!(KosmSvcDesc, max_ring_entries),
            offset_of!(KosmSvcDesc, reserved),
            size_of::<KosmRingHdr>(),
            align_of::<KosmRingHdr>(),
            offset_of!(KosmRingHdr, magic),
            offset_of!(KosmRingHdr, version),
            offset_of!(KosmRingHdr, service_id),
            offset_of!(KosmRingHdr, queue_id),
            offset_of!(KosmRingHdr, capacity),
            offset_of!(KosmRingHdr, entry_size),
            offset_of!(KosmRingHdr, desc_offset),
            offset_of!(KosmRingHdr, data_offset),
            offset_of!(KosmRingHdr, data_size),
            offset_of!(KosmRingHdr, flags),
            offset_of!(KosmRingHdr, msix_vector),
            offset_of!(KosmRingHdr, doorbell_offset),
            offset_of!(KosmRingHdr, region_size),
            offset_of!(KosmRingHdr, head),
            offset_of!(KosmRingHdr, prod_sleeping),
            offset_of!(KosmRingHdr, prod_epoch),
            offset_of!(KosmRingHdr, prod_kicks),
            offset_of!(KosmRingHdr, prod_full),
            offset_of!(KosmRingHdr, tail),
            offset_of!(KosmRingHdr, cons_sleeping),
            offset_of!(KosmRingHdr, irq_state),
            offset_of!(KosmRingHdr, epoch),
            offset_of!(KosmRingHdr, cons_flags),
            offset_of!(KosmRingHdr, cons_irqs),
            offset_of!(KosmRingHdr, cons_batches),
            offset_of!(KosmRingHdr, svc_state),
            size_of::<KosmDesc>(),
            align_of::<KosmDesc>(),
            offset_of!(KosmDesc, cookie),
            offset_of!(KosmDesc, offset),
            offset_of!(KosmDesc, len),
            offset_of!(KosmDesc, opcode),
            offset_of!(KosmDesc, flags),
            offset_of!(KosmDesc, status_or_aux),
            offset_of!(KosmDesc, meta),
            size_of::<KosmAdminPage>(),
            align_of::<KosmAdminPage>(),
            offset_of!(KosmAdminPage, magic),
            offset_of!(KosmAdminPage, version),
            offset_of!(KosmAdminPage, host_epoch),
            offset_of!(KosmAdminPage, host_state),
            offset_of!(KosmAdminPage, active_features),
            offset_of!(KosmAdminPage, num_services),
            offset_of!(KosmAdminPage, reserved0),
            offset_of!(KosmAdminPage, clock_seq),
            offset_of!(KosmAdminPage, clock_flags),
            offset_of!(KosmAdminPage, vtimer_offset),
            offset_of!(KosmAdminPage, host_counter),
            offset_of!(KosmAdminPage, counter_frequency),
            offset_of!(KosmAdminPage, host_wall_ns),
            offset_of!(KosmAdminPage, host_pressure_level),
            offset_of!(KosmAdminPage, memctrl_flags),
            offset_of!(KosmAdminPage, host_available_bytes),
            offset_of!(KosmAdminPage, guest_target_bytes),
            offset_of!(KosmAdminPage, hostmem_used_bytes),
            offset_of!(KosmAdminPage, service_epochs),
            offset_of!(KosmAdminPage, service_states),
            offset_of!(KosmAdminPage, _reserved_tail),
            KOSM_BUS_ADMIN_PAGE_SIZE,
            KOSM_INPUT_SLICE_HDR_OFFSET,
            KOSM_INPUT_SLICE_DESC_OFFSET,
            KOSM_INPUT_SLICE_CAPACITY,
            KOSM_INPUT_SLICE_ENTRY_SIZE,
            KOSM_INPUT_SVC_STATE_ACTIVE_PTR_OFF,
            KOSM_INPUT_SVC_STATE_CAPS_OFF,
            size_of::<KosmInputEvent>(),
            align_of::<KosmInputEvent>(),
            offset_of!(KosmInputEvent, kind),
            offset_of!(KosmInputEvent, flags),
            offset_of!(KosmInputEvent, pad),
            offset_of!(KosmInputEvent, code),
            offset_of!(KosmInputEvent, value),
            offset_of!(KosmInputEvent, seq_or_ts),
            KOSM_STREAM_CH_AGENT,
            KOSM_STREAM_CH_CLIPBOARD,
            KOSM_STREAM_CH_DROP,
            KOSM_STREAM_CH_VDEC,
            KOSM_STREAM_CH_APPS,
            KOSM_STREAM_CH_COUNT,
            KOSM_STREAM_RING_DATA_OFFSET,
            KOSM_STREAM_RING_ENTRY_SIZE,
            KOSM_STREAM_VDEC_TX_OFFSET,
            KOSM_STREAM_VDEC_TX_DATA_SIZE,
            KOSM_STREAM_VDEC_RX_OFFSET,
            KOSM_STREAM_VDEC_RX_DATA_SIZE,
            KOSM_STREAM_VDEC_USED_SIZE,
            KOSM_STREAM_AGENT_TX_OFFSET,
            KOSM_STREAM_AGENT_TX_DATA_SIZE,
            KOSM_STREAM_AGENT_RX_OFFSET,
            KOSM_STREAM_AGENT_RX_DATA_SIZE,
            KOSM_STREAM_CLIPBOARD_TX_OFFSET,
            KOSM_STREAM_CLIPBOARD_TX_DATA_SIZE,
            KOSM_STREAM_CLIPBOARD_RX_OFFSET,
            KOSM_STREAM_CLIPBOARD_RX_DATA_SIZE,
            KOSM_STREAM_DROP_TX_OFFSET,
            KOSM_STREAM_DROP_TX_DATA_SIZE,
            KOSM_STREAM_DROP_RX_OFFSET,
            KOSM_STREAM_DROP_RX_DATA_SIZE,
            KOSM_STREAM_APPS_TX_OFFSET,
            KOSM_STREAM_APPS_TX_DATA_SIZE,
            KOSM_STREAM_APPS_RX_OFFSET,
            KOSM_STREAM_APPS_RX_DATA_SIZE,
            KOSM_STREAM_SHM_USED_SIZE,
            KOSM_STREAM_STATE_HOST_CONN_OFF,
            KOSM_STREAM_STATE_GUEST_CONN_OFF,
            KOSM_STREAM_STATE_DIRECT_SHM_OFF,
            KOSM_VDEC_SHM_MAGIC,
            KOSM_VDEC_SHM_VERSION,
            KOSM_VDEC_SHM_NUM_FDS,
            size_of::<KosmVdecShmHello>(),
            align_of::<KosmVdecShmHello>(),
            offset_of!(KosmVdecShmHello, magic),
            offset_of!(KosmVdecShmHello, version),
            offset_of!(KosmVdecShmHello, slice_size),
            KOSM_FS_GHFS_SHM_MAGIC,
            KOSM_FS_GHFS_SHM_VERSION,
            KOSM_FS_GHFS_SHM_SIZE,
            KOSM_FS_DEPTH,
            KOSM_FS_SLOT_BYTES,
            KOSM_FS_SLOT_MAX_READ,
            KOSM_FS_JUMBO_BYTES,
            KOSM_FS_INVAL_RING,
            KOSM_FS_INVAL_PATH_MAX,
            KOSM_FS_NOTIFY_RING,
            KOSM_FS_NOTIFY_BYTES,
            KOSM_FS_GHFS_INVAL_PATHS_OFF,
            KOSM_FS_GHFS_NOTIFY_BUFS_OFF,
            KOSM_FS_GHFS_SLOTS_OFF,
            KOSM_FS_GHFS_JUMBO_OFF,
            KOSM_FS_CTRL_MAGIC,
            KOSM_FS_CTRL_OFF,
            KOSM_FS_REQ_RING_OFF,
            KOSM_FS_REP_RING_OFF,
            KOSM_FS_NOTIFY_RING_OFF,
            KOSM_FS_RING_CAPACITY,
            KOSM_FS_RING_DESC_OFF,
            size_of::<KosmFsCtrlHeader>(),
            align_of::<KosmFsCtrlHeader>(),
            offset_of!(KosmFsCtrlHeader, magic),
            offset_of!(KosmFsCtrlHeader, version),
            offset_of!(KosmFsCtrlHeader, flags),
            offset_of!(KosmFsCtrlHeader, cache_ms),
            offset_of!(KosmFsCtrlHeader, max_read),
            offset_of!(KosmFsCtrlHeader, max_write),
            offset_of!(KosmFsCtrlHeader, depth),
            offset_of!(KosmFsCtrlHeader, _pad0),
            offset_of!(KosmFsCtrlHeader, fsd_epoch),
            offset_of!(KosmFsCtrlHeader, host_restarts),
            offset_of!(KosmFsCtrlHeader, req_ring_off),
            offset_of!(KosmFsCtrlHeader, rep_ring_off),
            offset_of!(KosmFsCtrlHeader, notify_ring_off),
            offset_of!(KosmFsCtrlHeader, slots_off),
            offset_of!(KosmFsCtrlHeader, jumbo_off),
            offset_of!(KosmFsCtrlHeader, notify_bufs_off),
            offset_of!(KosmFsCtrlHeader, tag),
            offset_of!(KosmFsCtrlHeader, _reserved),
            size_of::<KosmFsReqDesc>(),
            align_of::<KosmFsReqDesc>(),
            offset_of!(KosmFsReqDesc, token),
            offset_of!(KosmFsReqDesc, len),
            offset_of!(KosmFsReqDesc, aux),
            offset_of!(KosmFsReqDesc, slot),
            offset_of!(KosmFsReqDesc, flags),
            offset_of!(KosmFsReqDesc, _pad),
            offset_of!(KosmFsReqDesc, _reserved),
            size_of::<KosmFsRepDesc>(),
            align_of::<KosmFsRepDesc>(),
            offset_of!(KosmFsRepDesc, token),
            offset_of!(KosmFsRepDesc, len),
            offset_of!(KosmFsRepDesc, error),
            offset_of!(KosmFsRepDesc, slot),
            offset_of!(KosmFsRepDesc, flags),
            offset_of!(KosmFsRepDesc, _pad),
            offset_of!(KosmFsRepDesc, _reserved),
            size_of::<KosmFsNotifyDesc>(),
            align_of::<KosmFsNotifyDesc>(),
            offset_of!(KosmFsNotifyDesc, seq),
            offset_of!(KosmFsNotifyDesc, len),
            offset_of!(KosmFsNotifyDesc, notify_code),
            offset_of!(KosmFsNotifyDesc, slot),
            offset_of!(KosmFsNotifyDesc, flags),
            offset_of!(KosmFsNotifyDesc, _pad),
            offset_of!(KosmFsNotifyDesc, _reserved),
            KOSM_NET_MAGIC,
            KOSM_NET_VERSION,
            KOSM_NET_MAX_QUEUES,
            KOSM_NET_DEFAULT_QUEUES,
            KOSM_NET_RING_ENTRIES,
            KOSM_NET_DEFAULT_MTU,
            KOSM_NET_RINGS_BASE_OFF,
            KOSM_NET_RING_REGION_SIZE,
            KOSM_NET_RING_CTRL_OFF,
            KOSM_NET_RING_DESC_OFF,
            KOSM_NET_ARENAS_BASE_OFF,
            KOSM_NET_ARENA_SIZE_2Q,
            KOSM_NET_ARENA_SIZE_4Q,
            KOSM_NET_DEFAULT_GUEST_IPV4,
            KOSM_NET_DEFAULT_GW_IPV4,
            KOSM_NET_DEFAULT_DNS_IPV4,
            size_of::<KosmNetHeader>(),
            align_of::<KosmNetHeader>(),
            offset_of!(KosmNetHeader, magic),
            offset_of!(KosmNetHeader, version),
            offset_of!(KosmNetHeader, features),
            offset_of!(KosmNetHeader, link_state),
            offset_of!(KosmNetHeader, mtu),
            offset_of!(KosmNetHeader, num_queues),
            offset_of!(KosmNetHeader, ring_entries),
            offset_of!(KosmNetHeader, mac),
            offset_of!(KosmNetHeader, _pad0),
            offset_of!(KosmNetHeader, tx_ring_off),
            offset_of!(KosmNetHeader, rx_ring_off),
            offset_of!(KosmNetHeader, tx_arena_off),
            offset_of!(KosmNetHeader, rx_arena_off),
            offset_of!(KosmNetHeader, tx_arena_size),
            offset_of!(KosmNetHeader, rx_arena_size),
            offset_of!(KosmNetHeader, guest_ipv4),
            offset_of!(KosmNetHeader, gw_ipv4),
            offset_of!(KosmNetHeader, dns_ipv4),
            offset_of!(KosmNetHeader, mask_ipv4),
            offset_of!(KosmNetHeader, _reserved),
            size_of::<KosmNetRingCtrl>(),
            align_of::<KosmNetRingCtrl>(),
            offset_of!(KosmNetRingCtrl, arena_tail),
            offset_of!(KosmNetRingCtrl, _pad0),
            offset_of!(KosmNetRingCtrl, packets),
            offset_of!(KosmNetRingCtrl, bytes),
            offset_of!(KosmNetRingCtrl, drops),
            offset_of!(KosmNetRingCtrl, _reserved),
            size_of::<KosmNetDesc>(),
            align_of::<KosmNetDesc>(),
            offset_of!(KosmNetDesc, data_off),
            offset_of!(KosmNetDesc, data_len),
            offset_of!(KosmNetDesc, arena_next),
            offset_of!(KosmNetDesc, flags),
            offset_of!(KosmNetDesc, hdr_len),
            offset_of!(KosmNetDesc, csum_start),
            offset_of!(KosmNetDesc, csum_offset),
            offset_of!(KosmNetDesc, gso_size),
            offset_of!(KosmNetDesc, _pad),
            offset_of!(KosmNetDesc, _reserved),
            KOSM_AUDIO_MAGIC,
            KOSM_AUDIO_VERSION,
            KOSM_AUDIO_DEFAULT_RATE,
            KOSM_AUDIO_DEFAULT_CHANNELS,
            KOSM_AUDIO_DEFAULT_PERIOD_FRAMES,
            KOSM_AUDIO_DEFAULT_VOLUME,
            KOSM_AUDIO_RING_DATA_OFF,
            KOSM_AUDIO_PLAYBACK_RING_OFF,
            KOSM_AUDIO_PLAYBACK_RING_CAP,
            KOSM_AUDIO_CAPTURE_RING_OFF,
            KOSM_AUDIO_CAPTURE_RING_CAP,
            size_of::<KosmAudioHeader>(),
            align_of::<KosmAudioHeader>(),
            offset_of!(KosmAudioHeader, magic),
            offset_of!(KosmAudioHeader, version),
            offset_of!(KosmAudioHeader, capabilities),
            offset_of!(KosmAudioHeader, playback_rate),
            offset_of!(KosmAudioHeader, playback_channels),
            offset_of!(KosmAudioHeader, playback_format),
            offset_of!(KosmAudioHeader, playback_period_frames),
            offset_of!(KosmAudioHeader, capture_rate),
            offset_of!(KosmAudioHeader, capture_channels),
            offset_of!(KosmAudioHeader, capture_format),
            offset_of!(KosmAudioHeader, capture_period_frames),
            offset_of!(KosmAudioHeader, mixer_volume),
            offset_of!(KosmAudioHeader, mixer_muted),
            offset_of!(KosmAudioHeader, playback_active),
            offset_of!(KosmAudioHeader, capture_active),
            offset_of!(KosmAudioHeader, host_playback_running),
            offset_of!(KosmAudioHeader, host_capture_running),
            offset_of!(KosmAudioHeader, playback_ring_off),
            offset_of!(KosmAudioHeader, playback_ring_cap),
            offset_of!(KosmAudioHeader, capture_ring_off),
            offset_of!(KosmAudioHeader, capture_ring_cap),
            offset_of!(KosmAudioHeader, _pad0),
            offset_of!(KosmAudioHeader, playback_frames_consumed),
            offset_of!(KosmAudioHeader, playback_underruns),
            offset_of!(KosmAudioHeader, capture_frames_produced),
            offset_of!(KosmAudioHeader, capture_overruns),
            offset_of!(KosmAudioHeader, _reserved),
        );

        assert_eq!(actual, expected, "C header and Rust ABI diverged");
    }

    #[test]
    fn fs_net_audio_ring_geometries_and_helpers() {
        // FS slot/ring offset helpers & RingGeometry validation
        assert_eq!(fs_slot_offset(0), Some(KOSM_FS_GHFS_SLOTS_OFF));
        assert_eq!(
            fs_slot_offset(31),
            Some(KOSM_FS_GHFS_SLOTS_OFF + 31 * KOSM_FS_SLOT_BYTES)
        );
        assert_eq!(fs_slot_offset(32), None);
        assert_eq!(fs_inval_path_offset(0), Some(KOSM_FS_GHFS_INVAL_PATHS_OFF));
        assert_eq!(fs_inval_path_offset(64), None);
        assert_eq!(fs_notify_buf_offset(0), Some(KOSM_FS_GHFS_NOTIFY_BUFS_OFF));
        assert_eq!(fs_notify_buf_offset(64), None);

        let fs_ctrl = KosmFsCtrlHeader::new_zeroed();
        fs_ctrl.set_tag(b"guesthouse");
        assert_eq!(&fs_ctrl.tag_bytes()[..11], b"guesthouse\0");

        for (ring_off, queue_id, msix, dir_flag) in [
            (
                KOSM_FS_REQ_RING_OFF,
                KOSM_FS_QUEUE_REQ,
                KOSM_BUS_MSIX_NONE,
                KOSM_BUS_RING_F_GUEST_TO_HOST,
            ),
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

            let slice_size = if layout.isolated_vdec_slice {
                KOSM_BUS_BAR4_VDEC_SIZE
            } else {
                KOSM_BUS_BAR4_STREAM_SIZE
            };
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
}
