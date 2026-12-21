// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Core Kosm-Bus v1.0 PCI identity, BAR 0/BAR 4 geometry, feature bits,
//! service directory identifiers, MSI-X vectors, and control enums.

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
