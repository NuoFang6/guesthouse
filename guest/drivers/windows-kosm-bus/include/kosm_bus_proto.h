/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0 OR MIT
 *
 * Kosm-Bus v1.0 wire ABI for the Profil B paravirtual PCIe hub (00:06.1,
 * PCI 1af4:10f2, sibling to the Kosmodrom GPU function 1af4:10f1 at 00:06.0).
 *
 * Freestanding header shared by Linux guest kernel drivers (__KERNEL__),
 * Windows WDK drivers (_KERNEL_MODE), QEMU, and macOS C/Objective-C helpers.
 * Mirrors shared/kosm-bus-proto/src/lib.rs byte-for-byte.
 *
 * Wire rules: plain C11, fixed-width little-endian fields, no pointers, no
 * enums or bools as struct field types, no bitfields, explicit padding, and
 * compile-time size/offset assertions on every structure and BAR layout.
 */

#ifndef KOSM_BUS_PROTO_H
#define KOSM_BUS_PROTO_H 1

#ifdef __KERNEL__
#include <linux/stddef.h>
#include <linux/types.h>
#else
#include <stddef.h>
#include <stdint.h>
#endif

#if defined(__BYTE_ORDER__) && __BYTE_ORDER__ != __ORDER_LITTLE_ENDIAN__
#error "kosm-bus: the wire is little-endian and so must be the build"
#endif

#if defined(__cplusplus) || (defined(__STDC_VERSION__) && __STDC_VERSION__ >= 202311L)
#define KOSM_BUS_STATIC_ASSERT(c, m) static_assert(c, m)
#else
#define KOSM_BUS_STATIC_ASSERT(c, m) _Static_assert(c, m)
#endif

#ifdef __cplusplus
extern "C" {
#endif

/* ------------------------------------------------------------------------
 * PCI Identity (Profil B: Hub at 00:06.1, sibling GPU at 00:06.0)
 * ------------------------------------------------------------------------ */

#define KOSM_BUS_PCI_VENDOR         0x1af4u
#define KOSM_BUS_PCI_DEVICE         0x10f2u
#define KOSM_BUS_PCI_REV            0x01u
#define KOSM_BUS_PCI_SUBSYS_VENDOR  0x5258u /* "RX" */
#define KOSM_BUS_PCI_SUBSYS_DEVICE  0x4b42u /* "KB" */
#define KOSM_BUS_PCI_CLASS          0x088000u /* Other system peripheral */

/* Profil B sibling Kosmodrom GPU PCI function (00:06.0). */
#define KOSM_BUS_GPU_PCI_VENDOR     0x1af4u
#define KOSM_BUS_GPU_PCI_DEVICE     0x10f1u

/* ------------------------------------------------------------------------
 * Alignment, Geometry, and BAR Numbers
 * ------------------------------------------------------------------------ */

#define KOSM_BUS_PAGE_SHIFT         14u
#define KOSM_BUS_PAGE_SIZE          16384u /* 0x4000, Apple Silicon host page */
#define KOSM_BUS_CACHE_LINE         128u   /* Apple Silicon cache line */

#define KOSM_BUS_MAX_SERVICES       16u
#define KOSM_BUS_MAX_QUEUES_PER_SVC 256u   /* 16 KiB doorbell page / 64 B stride */
#define KOSM_BUS_DOORBELL_STRIDE    64u

#define KOSM_BUS_MSIX_VECTORS_DEFAULT 32u
#define KOSM_BUS_MSIX_VECTORS_MAX     64u
#define KOSM_BUS_MSIX_NONE            0xffffffffu

#define KOSM_BUS_BAR_MMIO           0u     /* 512 KiB (32 x 16 KiB pages) */
#define KOSM_BUS_BAR_HOSTMEM        2u     /* Optional / GPU-unified hostmem window */
#define KOSM_BUS_BAR_SHM            4u     /* Default 64 MiB per-service POSIX-SHM */

#define KOSM_BUS_BAR0_PAGES         32u
#define KOSM_BUS_BAR0_SIZE          0x80000u       /* 512 KiB */
#define KOSM_BUS_BAR4_DEFAULT_SIZE  0x04000000ULL  /* 64 MiB */

/* ------------------------------------------------------------------------
 * BAR 0 MMIO Layout (32 x 16 KiB pages)
 *
 *   Page 0     (0x00000..0x03FFF): Global Control, Early-FB, Service Directory
 *   Pages 1..16 (0x04000..0x43FFF): 16 dedicated 16 KiB per-service doorbell pages
 *   Page 17    (0x44000..0x47FFF): MSI-X Vector Table (up to 64 vectors, default 32)
 *   Page 18    (0x48000..0x4BFFF): MSI-X PBA
 *   Pages 19..31 (0x4C000..0x7FFFF): Reserved
 * ------------------------------------------------------------------------ */

#define KOSM_BUS_MAGIC              0x4b425553u /* "KBUS" */
#define KOSM_BUS_PROTO_MAJOR        1u
#define KOSM_BUS_PROTO_MINOR        0u
#define KOSM_BUS_PROTO_VER          ((KOSM_BUS_PROTO_MAJOR << 16) | KOSM_BUS_PROTO_MINOR)

/* Page 0: Global Control & Capability Registers */
#define KOSM_BUS_REG_MAGIC           0x000u /* u32 RO: KOSM_BUS_MAGIC */
#define KOSM_BUS_REG_PROTO_VER       0x004u /* u32 RO: KOSM_BUS_PROTO_VER */
#define KOSM_BUS_REG_DEVICE_STATUS   0x008u /* u32 RW: KOSM_BUS_STATUS_* */
#define KOSM_BUS_REG_NUM_SERVICES    0x00cu /* u32 RO: 1..16 */
#define KOSM_BUS_REG_FEATURES_LO     0x010u /* u32 RO: global features[31:0] */
#define KOSM_BUS_REG_FEATURES_HI     0x014u /* u32 RO: global features[63:32] */
#define KOSM_BUS_REG_ACK_FEATURES_LO 0x018u /* u32 RW: guest ack features[31:0] */
#define KOSM_BUS_REG_ACK_FEATURES_HI 0x01cu /* u32 RW: guest ack features[63:32] */
#define KOSM_BUS_REG_ADMIN_RING_GPA  0x020u /* u64 RW: admin page / ring GPA */
#define KOSM_BUS_REG_ADMIN_RING_GPA_LO 0x020u
#define KOSM_BUS_REG_ADMIN_RING_GPA_HI 0x024u
#define KOSM_BUS_REG_VTIMER_OFFSET   0x028u /* u64 RO: host_counter - guest_cntvct */
#define KOSM_BUS_REG_VTIMER_OFFSET_LO 0x028u
#define KOSM_BUS_REG_VTIMER_OFFSET_HI 0x02cu
#define KOSM_BUS_REG_HOSTMEM_SIZE    0x030u /* u64 RO: BAR 2 hostmem size in bytes */
#define KOSM_BUS_REG_HOSTMEM_SIZE_LO 0x030u
#define KOSM_BUS_REG_HOSTMEM_SIZE_HI 0x034u
#define KOSM_BUS_REG_DISCARD_OFF     0x038u /* u64 RW: BAR 2 discard byte offset */
#define KOSM_BUS_REG_DISCARD_OFF_LO  0x038u
#define KOSM_BUS_REG_DISCARD_OFF_HI  0x03cu
#define KOSM_BUS_REG_DISCARD_LEN     0x040u /* u64 WO: BAR 2 discard len (triggers op) */
#define KOSM_BUS_REG_DISCARD_LEN_LO  0x040u
#define KOSM_BUS_REG_DISCARD_LEN_HI  0x044u
#define KOSM_BUS_REG_SHM_BAR4_SIZE   0x048u /* u64 RO: BAR 4 SHM size in bytes */
#define KOSM_BUS_REG_SHM_BAR4_SIZE_LO 0x048u
#define KOSM_BUS_REG_SHM_BAR4_SIZE_HI 0x04cu
#define KOSM_BUS_REG_SVC_SELECT      0x050u /* u32 RW: target service index (0..15) */
#define KOSM_BUS_REG_SVC_CMD         0x054u /* u32 WO: KOSM_BUS_SVC_CMD_* */
#define KOSM_BUS_REG_SVC_ARG0        0x058u /* u64 RW: command argument 0 */
#define KOSM_BUS_REG_SVC_ARG0_LO     0x058u
#define KOSM_BUS_REG_SVC_ARG0_HI     0x05cu
#define KOSM_BUS_REG_SVC_ARG1        0x060u /* u64 RW: command argument 1 */
#define KOSM_BUS_REG_SVC_ARG1_LO     0x060u
#define KOSM_BUS_REG_SVC_ARG1_HI     0x064u
#define KOSM_BUS_REG_SVC_STATUS      0x068u /* u32 RO: KOSM_BUS_SVC_STATUS_* */

/* DEVICE_STATUS bits */
#define KOSM_BUS_STATUS_HOST_READY   (1u << 0)
#define KOSM_BUS_STATUS_GUEST_OK     (1u << 1)
#define KOSM_BUS_STATUS_RESET_REQ    (1u << 2)
#define KOSM_BUS_STATUS_HOST_GONE    (1u << 3)
#define KOSM_BUS_STATUS_PAUSED       (1u << 4)

/* SVC_CMD opcodes */
#define KOSM_BUS_SVC_CMD_NONE        0u
#define KOSM_BUS_SVC_CMD_BIND_RING   1u
#define KOSM_BUS_SVC_CMD_RESET_SVC   2u
#define KOSM_BUS_SVC_CMD_ENABLE_SVC  3u
#define KOSM_BUS_SVC_CMD_DISABLE_SVC 4u

/* SVC_STATUS result codes */
#define KOSM_BUS_SVC_STATUS_OK       0u
#define KOSM_BUS_SVC_STATUS_BUSY     1u
#define KOSM_BUS_SVC_STATUS_EINVAL   2u
#define KOSM_BUS_SVC_STATUS_ENOENT   3u
#define KOSM_BUS_SVC_STATUS_ENOSYS   4u
#define KOSM_BUS_SVC_STATUS_EIO      5u

/* Page 0: Early-FB Registers (0x100..0x11C, compatible with kosmfb.rom) */
#define KOSM_BUS_REG_FB_BASE         0x100u
#define KOSM_BUS_REG_FB_ENABLE       0x100u /* rw: 1 on, 0 off */
#define KOSM_BUS_REG_FB_MODE_COUNT   0x104u /* ro: offered modes, 0 while off */
#define KOSM_BUS_REG_FB_MODE_SELECT  0x108u /* rw: selected mode index */
#define KOSM_BUS_REG_FB_MODE_SIZE    0x10cu /* ro: height << 16 | width, or NONE */
#define KOSM_BUS_REG_FB_PAGE         0x110u /* rw: framebuffer GPA >> 14 */
#define KOSM_BUS_REG_FB_LENGTH       0x114u /* rw: framebuffer bytes */
#define KOSM_BUS_REG_FB_DEPTH        0x118u /* rw: bits per pixel (32) */
#define KOSM_BUS_REG_FB_MODE         0x11cu /* wo: height << 16 | width: show */
#define KOSM_BUS_REG_FB_END          0x120u

#define KOSM_BUS_FB_ENABLE_OFF       0u
#define KOSM_BUS_FB_ENABLE_ON        1u
#define KOSM_BUS_FB_MODE_NONE        0xffffffffu

/* Page 0: Service Directory (16 x 64 B at 0x1000..0x13FF) */
#define KOSM_BUS_REG_SVC_DIR_BASE    0x1000u
#define KOSM_BUS_REG_SVC_DIR_STRIDE  64u
#define KOSM_BUS_REG_SVC_DIR_END     0x1400u

/* Pages 1..16: Dedicated 16 KiB per-service doorbell pages */
#define KOSM_BUS_DOORBELL_BASE       0x04000u /* Page 1 */
#define KOSM_BUS_DOORBELL_END        0x44000u /* End of Page 16 */

/* Pages 17..18: MSI-X Table & PBA */
#define KOSM_BUS_MSIX_TABLE_OFFSET   0x44000u /* Page 17 */
#define KOSM_BUS_MSIX_PBA_OFFSET     0x48000u /* Page 18 */

static inline uint32_t kosm_bus_svc_dir_offset(uint32_t svc_id)
{
	return KOSM_BUS_REG_SVC_DIR_BASE + svc_id * KOSM_BUS_REG_SVC_DIR_STRIDE;
}

static inline uint32_t kosm_bus_doorbell_page_offset(uint32_t svc_id)
{
	return KOSM_BUS_DOORBELL_BASE + svc_id * KOSM_BUS_PAGE_SIZE;
}

static inline uint32_t kosm_bus_doorbell_offset(uint32_t svc_id, uint32_t queue_id)
{
	return kosm_bus_doorbell_page_offset(svc_id) + queue_id * KOSM_BUS_DOORBELL_STRIDE;
}

/* ------------------------------------------------------------------------
 * Global Feature Bits (64-bit, advertised in FEATURES_LO/HI)
 * ------------------------------------------------------------------------ */

#define KOSM_BUS_F_MSIX                  (1ULL << 0)
#define KOSM_BUS_F_HOSTMEM_BAR2          (1ULL << 1)
#define KOSM_BUS_F_SHM_BAR4              (1ULL << 2)
#define KOSM_BUS_F_EARLY_FB              (1ULL << 3)
#define KOSM_BUS_F_DIRECT_DOORBELL_PAGES (1ULL << 4)
#define KOSM_BUS_F_IRQ_COALESCE          (1ULL << 5)
#define KOSM_BUS_F_CLOCK_SYNC            (1ULL << 6)
#define KOSM_BUS_F_HOTPLUG_SVC           (1ULL << 7)
#define KOSM_BUS_F_SVC_GPU               (1ULL << 8)
#define KOSM_BUS_F_SVC_INPUT             (1ULL << 9)
#define KOSM_BUS_F_SVC_FS                (1ULL << 10)
#define KOSM_BUS_F_SVC_STREAM            (1ULL << 11)
#define KOSM_BUS_F_SVC_NET               (1ULL << 12)
#define KOSM_BUS_F_SVC_AUDIO             (1ULL << 13)
#define KOSM_BUS_F_SVC_MEMCTRL           (1ULL << 14)
#define KOSM_BUS_F_SVC_ADMIN             (1ULL << 15)

/* ------------------------------------------------------------------------
 * Service IDs, Flags, and States
 * ------------------------------------------------------------------------ */

#define KOSM_BUS_SVC_ADMIN           0u
#define KOSM_BUS_SVC_GPU             1u
#define KOSM_BUS_SVC_INPUT           2u
#define KOSM_BUS_SVC_FS              3u
#define KOSM_BUS_SVC_STREAM          4u
#define KOSM_BUS_SVC_NET             5u
#define KOSM_BUS_SVC_AUDIO           6u
#define KOSM_BUS_SVC_MEMCTRL         7u
#define KOSM_BUS_SVC_COUNT_V1        8u

#define KOSM_BUS_SVC_F_ENABLED       (1u << 0)
#define KOSM_BUS_SVC_F_BAR4_SHM      (1u << 1)
#define KOSM_BUS_SVC_F_GUEST_RAM_OK  (1u << 2)
#define KOSM_BUS_SVC_F_ISOLATED_FD   (1u << 3)
#define KOSM_BUS_SVC_F_RESTARTABLE   (1u << 4)

#define KOSM_BUS_SVC_STATE_OFFLINE   0u
#define KOSM_BUS_SVC_STATE_READY     1u
#define KOSM_BUS_SVC_STATE_ACTIVE    2u
#define KOSM_BUS_SVC_STATE_RESETTING 3u
#define KOSM_BUS_SVC_STATE_ERROR     4u

/* ------------------------------------------------------------------------
 * MSI-X Vector Assignments (0..31)
 * ------------------------------------------------------------------------ */

#define KOSM_BUS_MSIX_ADMIN          0u

#define KOSM_BUS_MSIX_GPU_BASE       1u
#define KOSM_BUS_MSIX_GPU_COUNT      3u /* 1..3 */

#define KOSM_BUS_MSIX_INPUT_BASE     4u
#define KOSM_BUS_MSIX_INPUT_COUNT    2u /* 4..5 */

#define KOSM_BUS_MSIX_FS_BASE        6u
#define KOSM_BUS_MSIX_FS_COUNT       4u /* 6..9 */
#define KOSM_BUS_MSIX_FS_REP         6u /* FUSE reply ring completion */
#define KOSM_BUS_MSIX_FS_FSEVENTS    8u /* FSEvents Async Notify */
#define KOSM_BUS_MSIX_FS_NOTIFY      8u /* Alias for FUSE_NOTIFY / FSEvents */

#define KOSM_BUS_MSIX_STREAM_BASE      10u
#define KOSM_BUS_MSIX_STREAM_COUNT     6u /* 10..15 */
#define KOSM_BUS_MSIX_STREAM_AGENT     10u
#define KOSM_BUS_MSIX_STREAM_CLIPBOARD 11u
#define KOSM_BUS_MSIX_STREAM_DROP      12u
#define KOSM_BUS_MSIX_STREAM_VDEC      13u
#define KOSM_BUS_MSIX_STREAM_APPS      14u
#define KOSM_BUS_MSIX_STREAM_RESERVE   15u

#define KOSM_BUS_MSIX_NET_BASE       16u
#define KOSM_BUS_MSIX_NET_COUNT      8u /* 16..23 */
#define KOSM_BUS_MSIX_NET_RX_BASE    16u
#define KOSM_BUS_MSIX_NET_RX_COUNT   4u /* 16..19 */
#define KOSM_BUS_MSIX_NET_TX_BASE    20u
#define KOSM_BUS_MSIX_NET_TX_COUNT   4u /* 20..23 */

#define KOSM_BUS_MSIX_AUDIO_BASE     24u
#define KOSM_BUS_MSIX_AUDIO_COUNT    2u /* 24..25 */
#define KOSM_BUS_MSIX_AUDIO_PLAYBACK 24u
#define KOSM_BUS_MSIX_AUDIO_CAPTURE  25u

#define KOSM_BUS_MSIX_MEMCTRL        26u

#define KOSM_BUS_MSIX_RESERVE_BASE   27u
#define KOSM_BUS_MSIX_RESERVE_COUNT  5u /* 27..31 */

/* ------------------------------------------------------------------------
 * Default BAR 4 SHM Slice Offsets & Sizes (all 16 KiB aligned, <= 64 MiB)
 *
 * Exact sizeof(struct ghfs_shm) from qemu/mac/virtiofs/wire.h:
 *   16 KiB header + 64 KiB inval_paths + 32 KiB notify_bufs
 *   + 32 * 528 KiB slots + (8 MiB + 16 KiB) jumbo
 *   = 25,821,184 B (0x018a0000, 24.625 MiB).
 * BAR4_FS_SIZE is 26 MiB (0x01a00000) to hold the complete struct ghfs_shm
 * including its lazy-faulted 8 MiB jumbo buffer without truncation.
 * ------------------------------------------------------------------------ */

#define KOSM_BUS_GHFS_SHM_MIN_SIZE   0x018a0000ULL /* 25,821,184 B */

#define KOSM_BUS_BAR4_INPUT_OFFSET   0x00000000ULL
#define KOSM_BUS_BAR4_INPUT_SIZE     0x00010000ULL /* 64 KiB */

#define KOSM_BUS_BAR4_FS_OFFSET      0x00010000ULL
#define KOSM_BUS_BAR4_FS_SIZE        0x01a00000ULL /* 26 MiB */

#define KOSM_BUS_BAR4_VDEC_OFFSET    0x01a10000ULL /* Isolated Seatbelt FD */
#define KOSM_BUS_BAR4_VDEC_SIZE      0x00400000ULL /* 4 MiB */

#define KOSM_BUS_BAR4_STREAM_OFFSET  0x01e10000ULL /* Agent/Clip/Drop/Apps */
#define KOSM_BUS_BAR4_STREAM_SIZE    0x00c00000ULL /* 12 MiB */

#define KOSM_BUS_BAR4_NET_OFFSET     0x02a10000ULL /* smoltcp MQ TX/RX */
#define KOSM_BUS_BAR4_NET_SIZE       0x01000000ULL /* 16 MiB */

#define KOSM_BUS_BAR4_AUDIO_OFFSET   0x03a10000ULL /* PCM Playback + Capture */
#define KOSM_BUS_BAR4_AUDIO_SIZE     0x00200000ULL /* 2 MiB */

#define KOSM_BUS_BAR4_ADMIN_OFFSET   0x03c10000ULL /* Admin + MemCtrl */
#define KOSM_BUS_BAR4_ADMIN_SIZE     0x00200000ULL /* 2 MiB */

#define KOSM_BUS_BAR4_USED_SIZE      0x03e10000ULL /* 62.0625 MiB < 64 MiB */

/* ------------------------------------------------------------------------
 * IRQ Coalescing States (3-state self-negotiating MSI-X protocol)
 * ------------------------------------------------------------------------ */

#define KOSM_BUS_IRQ_ALWAYS          0u
#define KOSM_BUS_IRQ_ARMED           1u
#define KOSM_BUS_IRQ_FIRED           2u

/* Unprefixed aliases matching kosm_protocol.h values (1u / 2u). */
#ifndef KOSM_IRQ_ALWAYS
#define KOSM_IRQ_ALWAYS              0u
#endif
#ifndef KOSM_IRQ_ARMED
#define KOSM_IRQ_ARMED               1u
#endif
#ifndef KOSM_IRQ_FIRED
#define KOSM_IRQ_FIRED               2u
#endif

/* ------------------------------------------------------------------------
 * Ring & Descriptor Constants
 * ------------------------------------------------------------------------ */

#define KOSM_BUS_RING_MAGIC          0x4b524e47u /* "KRNG" */
#define KOSM_BUS_RING_VERSION        1u
#define KOSM_BUS_RING_MIN_CAPACITY   2u
#define KOSM_BUS_RING_MAX_CAPACITY   65536u

#define KOSM_BUS_RING_F_IRQ_COALESCE  (1u << 0)
#define KOSM_BUS_RING_F_INDIRECT_DATA (1u << 1)
#define KOSM_BUS_RING_F_GUEST_TO_HOST (1u << 2)
#define KOSM_BUS_RING_F_HOST_TO_GUEST (1u << 3)

#define KOSM_BUS_DESC_F_RESPONSE     (1u << 0)
#define KOSM_BUS_DESC_F_INDIRECT     (1u << 1)
#define KOSM_BUS_DESC_F_INLINE       (1u << 2)
#define KOSM_BUS_DESC_F_MORE         (1u << 3)
#define KOSM_BUS_DESC_F_URGENT       (1u << 4)
#define KOSM_BUS_DESC_F_ERROR        (1u << 5)
#define KOSM_BUS_DESC_F_NO_REPLY     (1u << 6)

/* Admin Page Constants */
#define KOSM_BUS_ADMIN_MAGIC         0x4b41444du /* "KADM" */
#define KOSM_BUS_ADMIN_PAGE_SIZE     4096u

#define KOSM_BUS_HOST_STARTING       0u
#define KOSM_BUS_HOST_READY          1u
#define KOSM_BUS_HOST_PAUSED         2u
#define KOSM_BUS_HOST_GONE           3u

#define KOSM_BUS_PRESSURE_NORMAL     0u
#define KOSM_BUS_PRESSURE_WARN       1u
#define KOSM_BUS_PRESSURE_CRITICAL   2u
#define KOSM_BUS_PRESSURE_EMERGENCY  3u

/* ------------------------------------------------------------------------
 * Wire Structures
 * ------------------------------------------------------------------------ */

/* Service Directory entry (64 bytes, 16 entries at BAR 0 0x1000..0x13FF). */
struct kosm_svc_desc {
	uint32_t service_id;       /* KOSM_BUS_SVC_* */
	uint32_t version;          /* service protocol major << 16 | minor */
	uint32_t flags;            /* KOSM_BUS_SVC_F_* */
	uint32_t state;            /* KOSM_BUS_SVC_STATE_* */
	uint16_t num_queues;       /* active queue count (0..256) */
	uint16_t msix_base;        /* first MSI-X vector */
	uint16_t msix_count;       /* number of MSI-X vectors */
	uint16_t doorbell_page;    /* BAR 0 page index (1..16) */
	uint64_t shm_offset;       /* BAR 4 slice byte offset (16 KiB aligned) */
	uint64_t shm_size;         /* BAR 4 slice byte size (16 KiB aligned) */
	uint64_t features;         /* service-specific feature bitmask */
	uint32_t epoch;            /* monotonic host restart epoch */
	uint32_t doorbell_stride;  /* bytes per queue in doorbell page (64) */
	uint32_t max_ring_entries; /* power-of-two ring capacity cap (0 = default) */
	uint32_t reserved;         /* must be 0 */
};

KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_svc_desc) == 64, "kosm_svc_desc size");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_svc_desc, service_id) == 0, "svc_desc.service_id");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_svc_desc, version) == 4, "svc_desc.version");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_svc_desc, flags) == 8, "svc_desc.flags");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_svc_desc, state) == 12, "svc_desc.state");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_svc_desc, num_queues) == 16, "svc_desc.num_queues");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_svc_desc, msix_base) == 18, "svc_desc.msix_base");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_svc_desc, msix_count) == 20, "svc_desc.msix_count");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_svc_desc, doorbell_page) == 22, "svc_desc.doorbell_page");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_svc_desc, shm_offset) == 24, "svc_desc.shm_offset");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_svc_desc, shm_size) == 32, "svc_desc.shm_size");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_svc_desc, features) == 40, "svc_desc.features");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_svc_desc, epoch) == 48, "svc_desc.epoch");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_svc_desc, doorbell_stride) == 52, "svc_desc.doorbell_stride");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_svc_desc, max_ring_entries) == 56, "svc_desc.max_ring_entries");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_svc_desc, reserved) == 60, "svc_desc.reserved");

/* Shared-memory SPSC ring header (512 bytes = 4 x 128 B cache lines). */
struct kosm_ring_hdr {
	/* Line 0 (0..128): Geometry & identity (immutable after bind) */
	uint32_t magic;            /* KOSM_BUS_RING_MAGIC */
	uint32_t version;          /* KOSM_BUS_RING_VERSION */
	uint32_t service_id;       /* KOSM_BUS_SVC_* */
	uint32_t queue_id;         /* 0..KOSM_BUS_MAX_QUEUES_PER_SVC-1 */
	uint32_t capacity;         /* power-of-two entry count */
	uint32_t entry_size;       /* bytes per descriptor (default 32) */
	uint32_t desc_offset;      /* byte offset of descriptor array from hdr */
	uint32_t data_offset;      /* byte offset of payload arena (0 if none) */
	uint32_t data_size;        /* byte length of payload arena (0 if none) */
	uint32_t flags;            /* KOSM_BUS_RING_F_* */
	uint32_t msix_vector;      /* assigned MSI-X vector or KOSM_BUS_MSIX_NONE */
	uint32_t doorbell_offset;  /* BAR 0 byte offset of doorbell register */
	uint64_t region_size;      /* total bytes of the enclosing ring region */
	uint8_t  pad0[72];

	/* Line 1 (128..256): Producer-owned hot cache line */
	uint64_t head;             /* monotonic produced descriptor index */
	uint32_t prod_sleeping;    /* Dekker flag: 1 when waiting for ring room */
	uint32_t prod_epoch;       /* producer lifecycle epoch */
	uint64_t prod_kicks;       /* doorbells/wakes sent by producer */
	uint64_t prod_full;        /* ring-full stalls or drops */
	uint8_t  pad1[96];

	/* Line 2 (256..384): Consumer-owned hot cache line */
	uint64_t tail;             /* monotonic consumed descriptor index */
	uint32_t cons_sleeping;    /* Dekker flag: 1 when consumer is parked */
	uint32_t irq_state;        /* KOSM_IRQ_ALWAYS / ARMED / FIRED */
	uint32_t epoch;            /* consumer/ring reset epoch */
	uint32_t cons_flags;       /* consumer status/hint flags (0 unless set) */
	uint64_t cons_irqs;        /* MSI-X notifications emitted by consumer */
	uint64_t cons_batches;     /* drain batches processed by consumer */
	uint8_t  pad2[88];

	/* Line 3 (384..512): Service-private state */
	uint8_t  svc_state[128];
};

KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_ring_hdr) == 512, "kosm_ring_hdr size");
KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_ring_hdr) == 4 * KOSM_BUS_CACHE_LINE, "ring_hdr 4 lines");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_ring_hdr, magic) == 0, "ring_hdr.magic");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_ring_hdr, region_size) == 48, "ring_hdr.region_size");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_ring_hdr, head) == 128, "ring_hdr.head");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_ring_hdr, prod_sleeping) == 136, "ring_hdr.prod_sleeping");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_ring_hdr, prod_epoch) == 140, "ring_hdr.prod_epoch");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_ring_hdr, prod_kicks) == 144, "ring_hdr.prod_kicks");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_ring_hdr, prod_full) == 152, "ring_hdr.prod_full");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_ring_hdr, tail) == 256, "ring_hdr.tail");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_ring_hdr, cons_sleeping) == 264, "ring_hdr.cons_sleeping");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_ring_hdr, irq_state) == 268, "ring_hdr.irq_state");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_ring_hdr, epoch) == 272, "ring_hdr.epoch");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_ring_hdr, cons_flags) == 276, "ring_hdr.cons_flags");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_ring_hdr, cons_irqs) == 280, "ring_hdr.cons_irqs");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_ring_hdr, cons_batches) == 288, "ring_hdr.cons_batches");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_ring_hdr, svc_state) == 384, "ring_hdr.svc_state");

/* Generic 32-byte ring descriptor. */
struct kosm_desc {
	uint64_t cookie;        /* correlation token */
	uint32_t offset;        /* byte offset in slice / data arena */
	uint32_t len;           /* payload byte length */
	uint16_t opcode;        /* service-specific operation code */
	uint16_t flags;         /* KOSM_BUS_DESC_F_* */
	int32_t  status_or_aux; /* completion status (<=0 errno) or aux param */
	uint64_t meta;          /* service-specific inline metadata */
};

KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_desc) == 32, "kosm_desc size");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_desc, cookie) == 0, "desc.cookie");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_desc, offset) == 8, "desc.offset");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_desc, len) == 12, "desc.len");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_desc, opcode) == 16, "desc.opcode");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_desc, flags) == 18, "desc.flags");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_desc, status_or_aux) == 20, "desc.status_or_aux");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_desc, meta) == 24, "desc.meta");

/* Shared Admin Page (4096 bytes, fits in one 4 KiB guest page or 16 KiB host page). */
struct kosm_admin_page {
	/* Line 0 (0..128): Hub identity and negotiated features */
	uint32_t magic;            /* KOSM_BUS_ADMIN_MAGIC */
	uint32_t version;          /* KOSM_BUS_PROTO_VER */
	uint32_t host_epoch;       /* monotonic host hub epoch */
	uint32_t host_state;       /* KOSM_BUS_HOST_* */
	uint64_t active_features;  /* negotiated KOSM_BUS_F_* bitmask */
	uint32_t num_services;     /* active service count (1..16) */
	uint32_t reserved0;        /* must be 0 */
	uint8_t  pad0[96];

	/* Line 1 (128..256): Clock seqlock (odd clock_seq while updating) */
	uint32_t clock_seq;
	uint32_t clock_flags;
	uint64_t vtimer_offset;     /* wrapping (host_counter - guest_cntvct) */
	uint64_t host_counter;      /* host monotonic counter at sample */
	uint64_t counter_frequency; /* ticks per second (e.g. 24000000) */
	uint64_t host_wall_ns;      /* host UNIX epoch ns at sample, 0 if absent */
	uint8_t  pad1[88];

	/* Line 2 (256..384): Host memory pressure & MemCtrl telemetry */
	uint32_t host_pressure_level; /* KOSM_BUS_PRESSURE_* */
	uint32_t memctrl_flags;       /* reserved, 0 */
	uint64_t host_available_bytes;
	uint64_t guest_target_bytes;
	uint64_t hostmem_used_bytes;
	uint8_t  pad2[96];

	/* Line 3 (384..512): Per-service live epochs and states */
	uint32_t service_epochs[KOSM_BUS_MAX_SERVICES];
	uint32_t service_states[KOSM_BUS_MAX_SERVICES];

	/* Lines 4..31 (512..4096): Reserved for v1.x extensions */
	uint8_t  reserved_tail[KOSM_BUS_ADMIN_PAGE_SIZE - 512];
};

KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_admin_page) == KOSM_BUS_ADMIN_PAGE_SIZE,
                       "kosm_admin_page size");
KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_admin_page) <= KOSM_BUS_PAGE_SIZE,
                       "kosm_admin_page fits host page");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_admin_page, magic) == 0, "admin.magic");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_admin_page, active_features) == 16, "admin.active_features");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_admin_page, clock_seq) == 128, "admin.clock_seq");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_admin_page, vtimer_offset) == 136, "admin.vtimer_offset");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_admin_page, host_counter) == 144, "admin.host_counter");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_admin_page, counter_frequency) == 152, "admin.counter_frequency");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_admin_page, host_wall_ns) == 160, "admin.host_wall_ns");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_admin_page, host_pressure_level) == 256, "admin.host_pressure_level");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_admin_page, service_epochs) == 384, "admin.service_epochs");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_admin_page, service_states) == 448, "admin.service_states");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_admin_page, reserved_tail) == 512, "admin.reserved_tail");

/* ------------------------------------------------------------------------
 * Service 2 (Input) BAR 4 Slice Sub-Layout
 *
 * File: <run_dir>/kosm-input.shm (64 KiB at BAR4 + 0x0000_0000)
 * Wake FIFO: <run_dir>/kosm-input.wake
 * ------------------------------------------------------------------------ */

#define KOSM_INPUT_SLICE_HDR_OFFSET         0u
#define KOSM_INPUT_SLICE_DESC_OFFSET        0x1000u /* 4096 */
#define KOSM_INPUT_SLICE_CAPACITY           2048u
#define KOSM_INPUT_SLICE_ENTRY_SIZE         16u

/* Offsets inside kosm_ring_hdr.svc_state (u32 LE fields) */
#define KOSM_INPUT_SVC_STATE_ACTIVE_PTR_OFF 0u
#define KOSM_INPUT_SVC_STATE_CAPS_OFF       4u

/* Capability bits inside svc_state[KOSM_INPUT_SVC_STATE_CAPS_OFF] */
#ifndef KOSM_INPUT_CAP_MOUSE
#define KOSM_INPUT_CAP_MOUSE                (1u << 0)
#endif
#ifndef KOSM_INPUT_CAP_TABLET
#define KOSM_INPUT_CAP_TABLET               (1u << 1)
#endif
#ifndef KOSM_INPUT_CAP_KBD
#define KOSM_INPUT_CAP_KBD                  (1u << 2)
#endif
#ifndef KOSM_INPUT_CAP_VIRTIO
#define KOSM_INPUT_CAP_VIRTIO               (1u << 3)
#endif

/* Input event encoding constants (matching mac/host/src/input_ring.rs) */
#ifndef KOSM_INPUT_ABS_MIN
#define KOSM_INPUT_ABS_MIN                  0
#endif
#ifndef KOSM_INPUT_ABS_MAX
#define KOSM_INPUT_ABS_MAX                  32767
#endif

#ifndef KOSM_INPUT_FLAG_SYNC
#define KOSM_INPUT_FLAG_SYNC                (1u << 0)
#endif
#ifndef KOSM_INPUT_FLAG_NO_COALESCE
#define KOSM_INPUT_FLAG_NO_COALESCE         (1u << 1)
#endif

#ifndef KOSM_INPUT_POINTER_TABLET
#define KOSM_INPUT_POINTER_TABLET           0u
#endif
#ifndef KOSM_INPUT_POINTER_MOUSE
#define KOSM_INPUT_POINTER_MOUSE            1u
#endif

#ifndef KOSM_INPUT_AXIS_X
#define KOSM_INPUT_AXIS_X                   0u
#endif
#ifndef KOSM_INPUT_AXIS_Y
#define KOSM_INPUT_AXIS_Y                   1u
#endif
#ifndef KOSM_INPUT_WHEEL_VERTICAL
#define KOSM_INPUT_WHEEL_VERTICAL           0u
#endif
#ifndef KOSM_INPUT_WHEEL_HORIZONTAL
#define KOSM_INPUT_WHEEL_HORIZONTAL         1u
#endif

#ifndef KOSM_INPUT_KIND_NOP
#define KOSM_INPUT_KIND_NOP                 0u
#define KOSM_INPUT_KIND_KEY                 1u
#define KOSM_INPUT_KIND_BTN                 2u
#define KOSM_INPUT_KIND_REL                 3u
#define KOSM_INPUT_KIND_ABS                 4u
#define KOSM_INPUT_KIND_WHEEL               5u
#define KOSM_INPUT_KIND_POINTER_TARGET      6u
#define KOSM_INPUT_KIND_SYNC                7u
#define KOSM_INPUT_KIND_REL_XY              8u
#define KOSM_INPUT_KIND_ABS_XY              9u
#endif

#ifndef KOSM_INPUT_BTN_LEFT
#define KOSM_INPUT_BTN_LEFT                 0u
#define KOSM_INPUT_BTN_MIDDLE               1u
#define KOSM_INPUT_BTN_RIGHT                2u
#define KOSM_INPUT_BTN_WHEEL_UP             3u
#define KOSM_INPUT_BTN_WHEEL_DOWN           4u
#define KOSM_INPUT_BTN_SIDE                 5u
#define KOSM_INPUT_BTN_EXTRA                6u
#define KOSM_INPUT_BTN_WHEEL_LEFT           7u
#define KOSM_INPUT_BTN_WHEEL_RIGHT          8u
#endif

/* Fixed 16-byte binary input event (matches mac/host/src/input_ring.rs::RingEvent). */
struct kosm_input_event {
	uint8_t  kind;
	uint8_t  flags;
	uint16_t pad;
	uint32_t code;
	int32_t  value;
	uint32_t seq_or_ts;
};

KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_input_event) == KOSM_INPUT_SLICE_ENTRY_SIZE,
                       "kosm_input_event size");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_input_event, kind) == 0, "input_event.kind");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_input_event, flags) == 1, "input_event.flags");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_input_event, pad) == 2, "input_event.pad");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_input_event, code) == 4, "input_event.code");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_input_event, value) == 8, "input_event.value");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_input_event, seq_or_ts) == 12, "input_event.seq_or_ts");

/* ------------------------------------------------------------------------
 * Service 4 (Stream) Channel IDs, Doorbell Queues, and BAR 4 Sub-Layout
 *
 * Files:
 *   <run_dir>/kosm-stream.shm       (12 MiB at BAR4 + 0x01e1_0000)
 *   <run_dir>/kosm-stream.wake      (FIFO, 1 byte = channel_id 0..4)
 *   <run_dir>/kosm-drop-space.wake  (FIFO, VMM->host space wakeup for Ch 2)
 *   anonymous unlinked vdec_shm_fd  (4 MiB at BAR4 + 0x01a1_0000)
 *
 * Each directional half is a 16 KiB-aligned byte-stream SPSC ring:
 *   +0x0000: struct kosm_ring_hdr (512 B; entry_size=1, capacity=data_size)
 *   +0x4000: power-of-two ring byte buffer (data_size bytes)
 * ------------------------------------------------------------------------ */

#define KOSM_STREAM_CH_AGENT                0u
#define KOSM_STREAM_CH_CLIPBOARD            1u
#define KOSM_STREAM_CH_DROP                 2u
#define KOSM_STREAM_CH_VDEC                 3u
#define KOSM_STREAM_CH_APPS                 4u
#define KOSM_STREAM_CH_COUNT                5u
#define KOSM_STREAM_NUM_QUEUES              (KOSM_STREAM_CH_COUNT * 2u)

#define KOSM_STREAM_RING_DATA_OFFSET        KOSM_BUS_PAGE_SIZE /* 0x4000 (16 KiB) */
#define KOSM_STREAM_RING_ENTRY_SIZE         1u

static inline uint32_t kosm_stream_tx_queue(uint32_t ch)
{
	return ch * 2u;
}

static inline uint32_t kosm_stream_rx_queue(uint32_t ch)
{
	return ch * 2u + 1u;
}

/* Isolated vdec_shm_fd (4 MiB at BAR4 + 0x01a1_0000): Ch 3 (VDEC, MSI-X 13) */
#define KOSM_STREAM_VDEC_TX_OFFSET          0x000000u
#define KOSM_STREAM_VDEC_TX_DATA_SIZE       0x200000u /* 2 MiB */
#define KOSM_STREAM_VDEC_TX_REGION_SIZE     0x204000u
#define KOSM_STREAM_VDEC_RX_OFFSET          0x204000u
#define KOSM_STREAM_VDEC_RX_DATA_SIZE       0x100000u /* 1 MiB */
#define KOSM_STREAM_VDEC_RX_REGION_SIZE     0x104000u
#define KOSM_STREAM_VDEC_USED_SIZE          0x308000u

/* Shared stream_shm_fd (12 MiB at BAR4 + 0x01e1_0000): Ch 0, 1, 2, 4 */
#define KOSM_STREAM_AGENT_TX_OFFSET         0x000000u
#define KOSM_STREAM_AGENT_TX_DATA_SIZE      0x080000u /* 512 KiB */
#define KOSM_STREAM_AGENT_TX_REGION_SIZE    0x084000u
#define KOSM_STREAM_AGENT_RX_OFFSET         0x084000u
#define KOSM_STREAM_AGENT_RX_DATA_SIZE      0x080000u /* 512 KiB */
#define KOSM_STREAM_AGENT_RX_REGION_SIZE    0x084000u

#define KOSM_STREAM_CLIPBOARD_TX_OFFSET      0x108000u
#define KOSM_STREAM_CLIPBOARD_TX_DATA_SIZE   0x100000u /* 1 MiB */
#define KOSM_STREAM_CLIPBOARD_TX_REGION_SIZE 0x104000u
#define KOSM_STREAM_CLIPBOARD_RX_OFFSET      0x20c000u
#define KOSM_STREAM_CLIPBOARD_RX_DATA_SIZE   0x100000u /* 1 MiB */
#define KOSM_STREAM_CLIPBOARD_RX_REGION_SIZE 0x104000u

#define KOSM_STREAM_DROP_TX_OFFSET          0x310000u
#define KOSM_STREAM_DROP_TX_DATA_SIZE       0x040000u /* 256 KiB */
#define KOSM_STREAM_DROP_TX_REGION_SIZE     0x044000u
#define KOSM_STREAM_DROP_RX_OFFSET          0x354000u
#define KOSM_STREAM_DROP_RX_DATA_SIZE       0x400000u /* 4 MiB */
#define KOSM_STREAM_DROP_RX_REGION_SIZE     0x404000u

#define KOSM_STREAM_APPS_TX_OFFSET          0x758000u
#define KOSM_STREAM_APPS_TX_DATA_SIZE       0x080000u /* 512 KiB */
#define KOSM_STREAM_APPS_TX_REGION_SIZE     0x084000u
#define KOSM_STREAM_APPS_RX_OFFSET          0x7dc000u
#define KOSM_STREAM_APPS_RX_DATA_SIZE       0x080000u /* 512 KiB */
#define KOSM_STREAM_APPS_RX_REGION_SIZE     0x084000u

#define KOSM_STREAM_SHM_USED_SIZE           0x860000u

/* Offsets inside stream kosm_ring_hdr.svc_state (u32 LE fields) */
#define KOSM_STREAM_STATE_HOST_CONN_OFF     0u /* 0=disconnected, 1=connected */
#define KOSM_STREAM_STATE_GUEST_CONN_OFF    4u /* 0=closed, 1=open */
#define KOSM_STREAM_STATE_DIRECT_SHM_OFF    8u /* 1=direct SHM fast-path, 0=socket bridge */

/* VDEC SCM_RIGHTS SHM upgrade greeting sent on <run_dir>/vdec.sock */
#define KOSM_VDEC_SHM_MAGIC                 0x4d485356u /* "VSHM" */
#define KOSM_VDEC_SHM_VERSION               1u
#define KOSM_VDEC_SHM_NUM_FDS               3u

/* 16 bytes accompanied by 3 SCM_RIGHTS fds: [0]=vdec_shm_fd, [1]=kick_rx_fd, [2]=irq_tx_fd */
struct kosm_vdec_shm_hello {
	uint32_t magic;      /* KOSM_VDEC_SHM_MAGIC */
	uint32_t version;    /* KOSM_VDEC_SHM_VERSION (1) */
	uint64_t slice_size; /* KOSM_BUS_BAR4_VDEC_SIZE (4 MiB) */
};

KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_vdec_shm_hello) == 16, "kosm_vdec_shm_hello size");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_vdec_shm_hello, magic) == 0, "vdec_hello.magic");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_vdec_shm_hello, version) == 4, "vdec_hello.version");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_vdec_shm_hello, slice_size) == 8, "vdec_hello.slice_size");

/* ------------------------------------------------------------------------
 * Service 3 (FS) BAR 4 Slice Sub-Layout (26 MiB at BAR4 + 0x0001_0000)
 *
 *   [0x0000_0000 .. 0x018a_0000): Exact struct ghfs_shm from wire.h
 *                                 (mapped at offset 0 by guesthouse-fsd --shm)
 *   [0x018a_0000 .. 0x0190_0000): 384 KiB guard gap
 *   [0x0190_0000 .. 0x0190_4000): struct kosm_fs_ctrl_header (Page 0 of ctrl)
 *   [0x0190_4000 .. 0x0190_8000): Request descriptor ring (64 x 32 B at +512)
 *   [0x0190_8000 .. 0x0190_c000): Reply descriptor ring   (64 x 32 B at +512)
 *   [0x0190_c000 .. 0x0191_0000): Notify descriptor ring  (64 x 32 B at +512)
 * ------------------------------------------------------------------------ */

/* Geometry mirrors of qemu/mac/virtiofs/wire.h (struct ghfs_shm) */
#define KOSM_FS_GHFS_SHM_MAGIC          0x4b4f534d46533032ULL /* "KOSMFS02" */
#define KOSM_FS_GHFS_SHM_VERSION        2u
#define KOSM_FS_GHFS_SHM_SIZE           0x018a0000u /* 25,821,184 B */
#define KOSM_FS_DEPTH                   32u
#define KOSM_FS_SLOT_BYTES              (528u * 1024u) /* 540,672 B */
#define KOSM_FS_SLOT_MAX_READ           (512u * 1024u) /* 524,288 B */
#define KOSM_FS_MAX_WRITE               (256u * 1024u) /* 262,144 B */
#define KOSM_FS_MAX_READ                (8u * 1024u * 1024u) /* 8 MiB */
#define KOSM_FS_JUMBO_BYTES             (8u * 1024u * 1024u + 16u * 1024u) /* 8,404,992 B */
#define KOSM_FS_INVAL_RING              64u
#define KOSM_FS_INVAL_PATH_MAX          1024u
#define KOSM_FS_NOTIFY_RING             64u
#define KOSM_FS_NOTIFY_BYTES            512u

/* Exact byte offsets inside struct ghfs_shm */
#define KOSM_FS_GHFS_HDR_OFF            0x00000000u
#define KOSM_FS_GHFS_INVAL_PATHS_OFF    0x00004000u /* +16 KiB */
#define KOSM_FS_GHFS_NOTIFY_BUFS_OFF    0x00014000u /* +80 KiB */
#define KOSM_FS_GHFS_SLOTS_OFF          0x0001c000u /* +112 KiB */
#define KOSM_FS_GHFS_JUMBO_OFF          0x0109c000u /* +17,416,192 B */

/* Control header & guest/host descriptor rings inside trailing 1 MiB */
#define KOSM_FS_CTRL_MAGIC              0x4b46534du /* "KFSM" */
#define KOSM_FS_CTRL_VERSION            1u
#define KOSM_FS_TAG_LEN                 32u

#define KOSM_FS_F_WRITABLE              (1u << 0)
#define KOSM_FS_F_PROJECT               (1u << 1)
#define KOSM_FS_F_NOFLUSH               (1u << 2)
#define KOSM_FS_F_QUARANTINE            (1u << 3)

#define KOSM_FS_QUEUE_REQ               0u
#define KOSM_FS_QUEUE_NOTIFY            1u
#define KOSM_FS_NUM_QUEUES              2u

#define KOSM_FS_CTRL_OFF                0x01900000u
#define KOSM_FS_REQ_RING_OFF            0x01904000u
#define KOSM_FS_REP_RING_OFF            0x01908000u
#define KOSM_FS_NOTIFY_RING_OFF         0x0190c000u
#define KOSM_FS_RING_REGION_SIZE        0x00004000u /* 16 KiB per ring */
#define KOSM_FS_RING_CAPACITY           64u
#define KOSM_FS_RING_DESC_OFF           512u        /* sizeof(struct kosm_ring_hdr) */

#define KOSM_FS_REQ_F_JUMBO             (1u << 0)
#define KOSM_FS_REQ_F_FORGET            (1u << 1)
#define KOSM_FS_REP_F_JUMBO             (1u << 0)

static inline uint32_t kosm_fs_slot_offset(uint16_t slot)
{
	return KOSM_FS_GHFS_SLOTS_OFF + (uint32_t)slot * KOSM_FS_SLOT_BYTES;
}

static inline uint32_t kosm_fs_inval_path_offset(uint16_t slot)
{
	return KOSM_FS_GHFS_INVAL_PATHS_OFF + (uint32_t)slot * KOSM_FS_INVAL_PATH_MAX;
}

static inline uint32_t kosm_fs_notify_buf_offset(uint16_t slot)
{
	return KOSM_FS_GHFS_NOTIFY_BUFS_OFF + (uint32_t)slot * KOSM_FS_NOTIFY_BYTES;
}

/* FS control header at KOSM_FS_CTRL_OFF (256 bytes, fits inside 16 KiB page). */
struct kosm_fs_ctrl_header {
	uint32_t magic;           /* KOSM_FS_CTRL_MAGIC ("KFSM") */
	uint32_t version;         /* KOSM_FS_CTRL_VERSION (1) */
	uint32_t flags;           /* KOSM_FS_F_* */
	uint32_t cache_ms;        /* FUSE attr/entry cache timeout in ms */
	uint32_t max_read;        /* negotiated max read bytes */
	uint32_t max_write;       /* negotiated max write bytes */
	uint32_t depth;           /* slot count (KOSM_FS_DEPTH = 32) */
	uint32_t pad0;            /* explicit alignment padding, 0 */
	uint64_t fsd_epoch;       /* atomic: monotonic fsd lifecycle epoch */
	uint64_t host_restarts;   /* atomic: count of fsd restarts */
	uint32_t req_ring_off;    /* KOSM_FS_REQ_RING_OFF */
	uint32_t rep_ring_off;    /* KOSM_FS_REP_RING_OFF */
	uint32_t notify_ring_off; /* KOSM_FS_NOTIFY_RING_OFF */
	uint32_t slots_off;       /* KOSM_FS_GHFS_SLOTS_OFF */
	uint32_t jumbo_off;       /* KOSM_FS_GHFS_JUMBO_OFF */
	uint32_t notify_bufs_off; /* KOSM_FS_GHFS_NOTIFY_BUFS_OFF */
	uint8_t  tag[KOSM_FS_TAG_LEN]; /* NUL-padded mount tag (e.g. "guesthouse") */
	uint8_t  reserved[152];
};

KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_fs_ctrl_header) == 256, "kosm_fs_ctrl_header size");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, magic) == 0, "fs_ctrl.magic");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, version) == 4, "fs_ctrl.version");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, flags) == 8, "fs_ctrl.flags");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, cache_ms) == 12, "fs_ctrl.cache_ms");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, max_read) == 16, "fs_ctrl.max_read");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, max_write) == 20, "fs_ctrl.max_write");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, depth) == 24, "fs_ctrl.depth");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, pad0) == 28, "fs_ctrl.pad0");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, fsd_epoch) == 32, "fs_ctrl.fsd_epoch");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, host_restarts) == 40, "fs_ctrl.host_restarts");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, req_ring_off) == 48, "fs_ctrl.req_ring_off");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, rep_ring_off) == 52, "fs_ctrl.rep_ring_off");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, notify_ring_off) == 56, "fs_ctrl.notify_ring_off");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, slots_off) == 60, "fs_ctrl.slots_off");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, jumbo_off) == 64, "fs_ctrl.jumbo_off");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, notify_bufs_off) == 68, "fs_ctrl.notify_bufs_off");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, tag) == 72, "fs_ctrl.tag");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_ctrl_header, reserved) == 104, "fs_ctrl.reserved");

/* FS request descriptor (32 bytes, guest -> host). */
struct kosm_fs_req_desc {
	uint64_t token;
	uint32_t len;
	uint32_t aux;
	uint16_t slot;
	uint16_t flags;    /* KOSM_FS_REQ_F_* */
	uint32_t pad;
	uint64_t reserved;
};

KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_fs_req_desc) == 32, "kosm_fs_req_desc size");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_req_desc, token) == 0, "fs_req.token");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_req_desc, len) == 8, "fs_req.len");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_req_desc, aux) == 12, "fs_req.aux");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_req_desc, slot) == 16, "fs_req.slot");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_req_desc, flags) == 18, "fs_req.flags");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_req_desc, pad) == 20, "fs_req.pad");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_req_desc, reserved) == 24, "fs_req.reserved");

/* FS reply descriptor (32 bytes, host -> guest). */
struct kosm_fs_rep_desc {
	uint64_t token;
	uint32_t len;
	int32_t  error;    /* 0 or negative Linux errno */
	uint16_t slot;
	uint16_t flags;    /* KOSM_FS_REP_F_* */
	uint32_t pad;
	uint64_t reserved;
};

KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_fs_rep_desc) == 32, "kosm_fs_rep_desc size");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_rep_desc, token) == 0, "fs_rep.token");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_rep_desc, len) == 8, "fs_rep.len");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_rep_desc, error) == 12, "fs_rep.error");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_rep_desc, slot) == 16, "fs_rep.slot");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_rep_desc, flags) == 18, "fs_rep.flags");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_rep_desc, pad) == 20, "fs_rep.pad");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_rep_desc, reserved) == 24, "fs_rep.reserved");

/* FS async notify descriptor (32 bytes, host -> guest). */
struct kosm_fs_notify_desc {
	uint64_t seq;
	uint32_t len;
	int32_t  notify_code; /* FUSE_NOTIFY_* code */
	uint16_t slot;
	uint16_t flags;
	uint32_t pad;
	uint64_t reserved;
};

KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_fs_notify_desc) == 32, "kosm_fs_notify_desc size");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_notify_desc, seq) == 0, "fs_notify.seq");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_notify_desc, len) == 8, "fs_notify.len");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_notify_desc, notify_code) == 12, "fs_notify.notify_code");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_notify_desc, slot) == 16, "fs_notify.slot");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_notify_desc, flags) == 18, "fs_notify.flags");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_notify_desc, pad) == 20, "fs_notify.pad");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_fs_notify_desc, reserved) == 24, "fs_notify.reserved");

/* ------------------------------------------------------------------------
 * Service 5 (Net) BAR 4 Slice Sub-Layout (16 MiB at BAR4 + 0x02a1_0000)
 *
 *   [0x0000_0000 .. 0x0000_4000): struct kosm_net_header (Page 0)
 *   [0x0000_4000 .. 0x0004_4000): 8 x 32 KiB control ring regions:
 *                                 TX 0..3 at 0x0000_4000 + q * 0x8000
 *                                 RX 0..3 at 0x0002_4000 + q * 0x8000
 *     Each 32 KiB ring region:
 *       +0x0000 .. +0x0200: struct kosm_ring_hdr     (512 B)
 *       +0x0200 .. +0x0280: struct kosm_net_ring_ctrl (128 B)
 *       +0x0280 .. +0x4280: 512 x struct kosm_net_desc (16,384 B)
 *   [0x0004_4000 .. 0x00f4_4000): Circular packet data arenas (15 MiB total)
 *                                 2Q: 4 x 0x003c_0000 (3,932,160 B each)
 *                                 4Q: 8 x 0x001e_0000 (1,966,080 B each)
 *
 * Doorbell Page 5 queues:
 *   0..3 = TX kick (queue q), 4..7 = RX replenish/kick (queue 4 + q).
 * MSI-X vectors:
 *   16..19 = RX queues 0..3, 20..23 = TX queues 0..3.
 * ------------------------------------------------------------------------ */

#define KOSM_NET_MAGIC                  0x4b4e4554u /* "KNET" */
#define KOSM_NET_VERSION                1u
#define KOSM_NET_MAX_QUEUES             4u
#define KOSM_NET_DEFAULT_QUEUES         2u
#define KOSM_NET_TX_QUEUE_BASE          0u
#define KOSM_NET_RX_QUEUE_BASE          4u
#define KOSM_NET_MAX_DOORBELL_QUEUES    (KOSM_NET_MAX_QUEUES * 2u)
#define KOSM_NET_RING_ENTRIES           512u

#define KOSM_NET_MIN_MTU                68u
#define KOSM_NET_DEFAULT_MTU            32768u
#define KOSM_NET_MAX_MTU                65535u
#define KOSM_NET_MIN_FRAME_LEN          14u
#define KOSM_NET_MAX_FRAME_LEN          65535u
#define KOSM_NET_ARENA_ALIGN            64u

/* Feature flags in kosm_net_header.features */
#define KOSM_NET_F_CSUM                 (1u << 0)
#define KOSM_NET_F_TSO4                 (1u << 1)
#define KOSM_NET_F_TSO6                 (1u << 2)
#define KOSM_NET_F_GRO                  (1u << 3)
#define KOSM_NET_F_MTU                  (1u << 4)
#define KOSM_NET_F_HOST_LOOPBACK_OFF    (1u << 5)

/* Link state bits in kosm_net_header.link_state */
#define KOSM_NET_LINK_UP                (1u << 0)

/* Descriptor flags in kosm_net_desc.flags */
#define KOSM_NET_DESC_F_NEEDS_CSUM      (1u << 0)
#define KOSM_NET_DESC_F_DATA_VALID      (1u << 1)
#define KOSM_NET_DESC_F_GSO_TCPV4       (1u << 2)
#define KOSM_NET_DESC_F_GSO_TCPV6       (1u << 3)
#define KOSM_NET_DESC_F_WRAPPED         (1u << 4)

/*
 * IPv4 addresses in kosm_net_header and KosmBusNetGuestFwd are stored as
 * host-order packed big-endian integers: (a << 24) | (b << 16) | (c << 8) | d
 * (matching Rust Ipv4Addr::to_bits() and C htonl() input).
 */
#define KOSM_NET_IPV4(a, b, c, d) \
	(((uint32_t)(a) << 24) | ((uint32_t)(b) << 16) | ((uint32_t)(c) << 8) | (uint32_t)(d))

#define KOSM_NET_DEFAULT_GUEST_IPV4     KOSM_NET_IPV4(10, 0, 2, 15)   /* 0x0a00020f */
#define KOSM_NET_DEFAULT_GW_IPV4        KOSM_NET_IPV4(10, 0, 2, 2)    /* 0x0a000202 */
#define KOSM_NET_DEFAULT_DNS_IPV4       KOSM_NET_IPV4(10, 0, 2, 3)    /* 0x0a000203 */
#define KOSM_NET_DEFAULT_MASK_IPV4      KOSM_NET_IPV4(255, 255, 255, 0) /* 0xffffff00 */

#define KOSM_NET_HDR_OFF                0x00000000u
#define KOSM_NET_RINGS_BASE_OFF         0x00004000u
#define KOSM_NET_RING_REGION_SIZE       0x00008000u /* 32 KiB per ring */
#define KOSM_NET_RING_CTRL_OFF          512u        /* sizeof(struct kosm_ring_hdr) */
#define KOSM_NET_RING_DESC_OFF          640u        /* 512 + sizeof(struct kosm_net_ring_ctrl) */
#define KOSM_NET_ARENAS_BASE_OFF        0x00044000u
#define KOSM_NET_ARENAS_TOTAL_SIZE      0x00f00000u /* 15 MiB total */
#define KOSM_NET_ARENA_SIZE_1Q          0x00780000u /* 2 x 7.5 MiB */
#define KOSM_NET_ARENA_SIZE_2Q          0x003c0000u /* 4 x 3.75 MiB (3,932,160 B) */
#define KOSM_NET_ARENA_SIZE_3Q          0x00280000u /* 6 x 2.5 MiB */
#define KOSM_NET_ARENA_SIZE_4Q          0x001e0000u /* 8 x 1.875 MiB (1,966,080 B) */

static inline uint32_t kosm_net_tx_queue(uint32_t q)
{
	return KOSM_NET_TX_QUEUE_BASE + q;
}

static inline uint32_t kosm_net_rx_queue(uint32_t q)
{
	return KOSM_NET_RX_QUEUE_BASE + q;
}

static inline uint32_t kosm_net_tx_ring_offset(uint32_t q)
{
	return KOSM_NET_RINGS_BASE_OFF + q * KOSM_NET_RING_REGION_SIZE;
}

static inline uint32_t kosm_net_rx_ring_offset(uint32_t q)
{
	return KOSM_NET_RINGS_BASE_OFF + (KOSM_NET_MAX_QUEUES + q) * KOSM_NET_RING_REGION_SIZE;
}

/* Net slice Page 0 header (256 bytes, fits inside 16 KiB page). */
struct kosm_net_header {
	uint32_t magic;                             /* KOSM_NET_MAGIC ("KNET") */
	uint32_t version;                           /* KOSM_NET_VERSION (1) */
	uint32_t features;                          /* KOSM_NET_F_* */
	uint32_t link_state;                        /* KOSM_NET_LINK_UP */
	uint32_t mtu;                               /* default 32768, max 65535 */
	uint16_t num_queues;                        /* active TX/RX queue pairs (1..4) */
	uint16_t ring_entries;                      /* KOSM_NET_RING_ENTRIES (512) */
	uint8_t  mac[6];                            /* guest NIC MAC address */
	uint16_t pad0;                              /* explicit alignment padding, 0 */
	uint32_t tx_ring_off[KOSM_NET_MAX_QUEUES];  /* TX ring offsets in BAR 4 Net slice */
	uint32_t rx_ring_off[KOSM_NET_MAX_QUEUES];  /* RX ring offsets in BAR 4 Net slice */
	uint32_t tx_arena_off[KOSM_NET_MAX_QUEUES]; /* TX data arena offsets */
	uint32_t rx_arena_off[KOSM_NET_MAX_QUEUES]; /* RX data arena offsets */
	uint32_t tx_arena_size;                     /* byte size of each TX arena */
	uint32_t rx_arena_size;                     /* byte size of each RX arena */
	uint32_t guest_ipv4;                        /* packed BE host-order IPv4 hint */
	uint32_t gw_ipv4;                           /* packed BE host-order gateway IPv4 */
	uint32_t dns_ipv4;                          /* packed BE host-order DNS IPv4 */
	uint32_t mask_ipv4;                         /* packed BE host-order netmask */
	uint8_t  reserved[136];
};

KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_net_header) == 256, "kosm_net_header size");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, magic) == 0, "net_hdr.magic");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, version) == 4, "net_hdr.version");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, features) == 8, "net_hdr.features");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, link_state) == 12, "net_hdr.link_state");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, mtu) == 16, "net_hdr.mtu");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, num_queues) == 20, "net_hdr.num_queues");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, ring_entries) == 22, "net_hdr.ring_entries");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, mac) == 24, "net_hdr.mac");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, pad0) == 30, "net_hdr.pad0");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, tx_ring_off) == 32, "net_hdr.tx_ring_off");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, rx_ring_off) == 48, "net_hdr.rx_ring_off");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, tx_arena_off) == 64, "net_hdr.tx_arena_off");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, rx_arena_off) == 80, "net_hdr.rx_arena_off");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, tx_arena_size) == 96, "net_hdr.tx_arena_size");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, rx_arena_size) == 100, "net_hdr.rx_arena_size");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, guest_ipv4) == 104, "net_hdr.guest_ipv4");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, gw_ipv4) == 108, "net_hdr.gw_ipv4");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, dns_ipv4) == 112, "net_hdr.dns_ipv4");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, mask_ipv4) == 116, "net_hdr.mask_ipv4");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_header, reserved) == 120, "net_hdr.reserved");

/* Per-ring arena consumer cursor and counters (128 bytes = 1 cache line at +512). */
struct kosm_net_ring_ctrl {
	uint32_t arena_tail; /* atomic consumer byte cursor into queue data arena */
	uint32_t pad0;
	uint64_t packets;    /* atomic completed packet counter */
	uint64_t bytes;      /* atomic completed byte counter */
	uint64_t drops;      /* atomic dropped packet counter */
	uint8_t  reserved[96];
};

KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_net_ring_ctrl) == 128, "kosm_net_ring_ctrl size");
KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_net_ring_ctrl) == KOSM_BUS_CACHE_LINE, "net_ring_ctrl 1 line");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_ring_ctrl, arena_tail) == 0, "net_ctrl.arena_tail");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_ring_ctrl, pad0) == 4, "net_ctrl.pad0");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_ring_ctrl, packets) == 8, "net_ctrl.packets");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_ring_ctrl, bytes) == 16, "net_ctrl.bytes");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_ring_ctrl, drops) == 24, "net_ctrl.drops");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_ring_ctrl, reserved) == 32, "net_ctrl.reserved");

/* Packet descriptor (32 bytes, 512 entries per ring starting at +640). */
struct kosm_net_desc {
	uint32_t data_off;    /* 64 B aligned byte offset into queue circular data arena */
	uint32_t data_len;    /* Ethernet frame length in bytes (14..=65535) */
	uint32_t arena_next;  /* producer arena cursor immediately after this frame */
	uint16_t flags;       /* KOSM_NET_DESC_F_* */
	uint16_t hdr_len;     /* L2+L3+L4 header length for GSO/TSO */
	uint16_t csum_start;  /* byte offset from frame start where checksum begins */
	uint16_t csum_offset; /* byte offset from csum_start to write checksum */
	uint16_t gso_size;    /* MSS for TSO/GSO */
	uint16_t pad;
	uint64_t reserved;
};

KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_net_desc) == 32, "kosm_net_desc size");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_desc, data_off) == 0, "net_desc.data_off");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_desc, data_len) == 4, "net_desc.data_len");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_desc, arena_next) == 8, "net_desc.arena_next");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_desc, flags) == 12, "net_desc.flags");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_desc, hdr_len) == 14, "net_desc.hdr_len");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_desc, csum_start) == 16, "net_desc.csum_start");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_desc, csum_offset) == 18, "net_desc.csum_offset");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_desc, gso_size) == 20, "net_desc.gso_size");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_desc, pad) == 22, "net_desc.pad");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_net_desc, reserved) == 24, "net_desc.reserved");

/* ------------------------------------------------------------------------
 * Service 6 (Audio) BAR 4 Slice Sub-Layout (2 MiB at BAR4 + 0x03a1_0000)
 *
 *   [0x0000_0000 .. 0x0000_4000): struct kosm_audio_header (Page 0)
 *   [0x0001_0000 .. 0x0009_4000): Playback byte-stream ring
 *                                 (+0x0000 kosm_ring_hdr, +0x4000 512 KiB PCM)
 *   [0x000a_0000 .. 0x0012_4000): Capture byte-stream ring
 *                                 (+0x0000 kosm_ring_hdr, +0x4000 512 KiB PCM)
 *
 * Doorbell Page 6 queues: 0 = playback kick/state, 1 = capture kick/state.
 * MSI-X vectors: 24 = playback, 25 = capture.
 * ------------------------------------------------------------------------ */

#define KOSM_AUDIO_MAGIC                0x4b415544u /* "KAUD" */
#define KOSM_AUDIO_VERSION              1u

#define KOSM_AUDIO_CAP_PLAYBACK         (1u << 0)
#define KOSM_AUDIO_CAP_CAPTURE          (1u << 1)
#define KOSM_AUDIO_CAP_FMT_S16_LE       (1u << 2)
#define KOSM_AUDIO_CAP_FMT_F32_LE       (1u << 3)

#define KOSM_AUDIO_FMT_S16_LE           1u
#define KOSM_AUDIO_FMT_F32_LE           2u

#define KOSM_AUDIO_DEFAULT_RATE         48000u
#define KOSM_AUDIO_DEFAULT_CHANNELS     2u
#define KOSM_AUDIO_DEFAULT_PERIOD_FRAMES 256u
#define KOSM_AUDIO_DEFAULT_VOLUME       204u
#define KOSM_AUDIO_MAX_VOLUME           255u

#define KOSM_AUDIO_QUEUE_PLAYBACK       0u
#define KOSM_AUDIO_QUEUE_CAPTURE        1u
#define KOSM_AUDIO_NUM_QUEUES           2u

#define KOSM_AUDIO_HDR_OFF              0x00000000u
#define KOSM_AUDIO_RING_DATA_OFF        KOSM_BUS_PAGE_SIZE /* 0x4000 (16 KiB) */
#define KOSM_AUDIO_PLAYBACK_RING_OFF    0x00010000u
#define KOSM_AUDIO_PLAYBACK_RING_CAP    0x00080000u /* 512 KiB PCM */
#define KOSM_AUDIO_PLAYBACK_REGION_SIZE 0x00084000u /* 16 KiB hdr + 512 KiB PCM */
#define KOSM_AUDIO_CAPTURE_RING_OFF     0x000a0000u
#define KOSM_AUDIO_CAPTURE_RING_CAP     0x00080000u /* 512 KiB PCM */
#define KOSM_AUDIO_CAPTURE_REGION_SIZE  0x00084000u /* 16 KiB hdr + 512 KiB PCM */

/* Audio slice Page 0 header (256 bytes, fits inside 16 KiB page). */
struct kosm_audio_header {
	uint32_t magic;                  /* KOSM_AUDIO_MAGIC ("KAUD") */
	uint32_t version;                /* KOSM_AUDIO_VERSION (1) */
	uint32_t capabilities;           /* KOSM_AUDIO_CAP_* */
	uint32_t playback_rate;          /* default 48000 Hz */
	uint16_t playback_channels;      /* default 2 */
	uint16_t playback_format;        /* KOSM_AUDIO_FMT_* */
	uint32_t playback_period_frames; /* default 256 */
	uint32_t capture_rate;           /* default 48000 Hz */
	uint16_t capture_channels;       /* default 2 */
	uint16_t capture_format;         /* KOSM_AUDIO_FMT_* */
	uint32_t capture_period_frames;  /* default 256 */
	uint32_t mixer_volume;           /* atomic 0..=255, default 204 */
	uint32_t mixer_muted;            /* atomic 0 | 1 */
	uint32_t playback_active;        /* atomic guest->host: 0=stopped, 1=running */
	uint32_t capture_active;         /* atomic guest->host: 0=stopped, 1=running */
	uint32_t host_playback_running;  /* atomic host->guest: 1 while AudioUnit active */
	uint32_t host_capture_running;   /* atomic host->guest: 1 while capture active */
	uint32_t playback_ring_off;      /* KOSM_AUDIO_PLAYBACK_RING_OFF */
	uint32_t playback_ring_cap;      /* KOSM_AUDIO_PLAYBACK_RING_CAP */
	uint32_t capture_ring_off;       /* KOSM_AUDIO_CAPTURE_RING_OFF */
	uint32_t capture_ring_cap;       /* KOSM_AUDIO_CAPTURE_RING_CAP */
	uint32_t pad0;                   /* explicit alignment padding, 0 */
	uint64_t playback_frames_consumed; /* atomic */
	uint64_t playback_underruns;       /* atomic */
	uint64_t capture_frames_produced;  /* atomic */
	uint64_t capture_overruns;         /* atomic */
	uint8_t  reserved[144];
};

KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_audio_header) == 256, "kosm_audio_header size");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, magic) == 0, "audio_hdr.magic");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, version) == 4, "audio_hdr.version");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, capabilities) == 8, "audio_hdr.capabilities");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, playback_rate) == 12, "audio_hdr.playback_rate");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, playback_channels) == 16, "audio_hdr.playback_channels");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, playback_format) == 18, "audio_hdr.playback_format");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, playback_period_frames) == 20, "audio_hdr.playback_period_frames");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, capture_rate) == 24, "audio_hdr.capture_rate");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, capture_channels) == 28, "audio_hdr.capture_channels");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, capture_format) == 30, "audio_hdr.capture_format");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, capture_period_frames) == 32, "audio_hdr.capture_period_frames");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, mixer_volume) == 36, "audio_hdr.mixer_volume");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, mixer_muted) == 40, "audio_hdr.mixer_muted");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, playback_active) == 44, "audio_hdr.playback_active");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, capture_active) == 48, "audio_hdr.capture_active");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, host_playback_running) == 52, "audio_hdr.host_playback_running");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, host_capture_running) == 56, "audio_hdr.host_capture_running");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, playback_ring_off) == 60, "audio_hdr.playback_ring_off");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, playback_ring_cap) == 64, "audio_hdr.playback_ring_cap");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, capture_ring_off) == 68, "audio_hdr.capture_ring_off");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, capture_ring_cap) == 72, "audio_hdr.capture_ring_cap");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, pad0) == 76, "audio_hdr.pad0");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, playback_frames_consumed) == 80, "audio_hdr.playback_frames_consumed");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, playback_underruns) == 88, "audio_hdr.playback_underruns");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, capture_frames_produced) == 96, "audio_hdr.capture_frames_produced");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, capture_overruns) == 104, "audio_hdr.capture_overruns");
KOSM_BUS_STATIC_ASSERT(offsetof(struct kosm_audio_header, reserved) == 112, "audio_hdr.reserved");

/* ------------------------------------------------------------------------
 * Compile-Time BAR 0 & BAR 4 Layout Invariants
 * ------------------------------------------------------------------------ */

KOSM_BUS_STATIC_ASSERT(KOSM_BUS_REG_SVC_DIR_BASE +
                       KOSM_BUS_MAX_SERVICES * sizeof(struct kosm_svc_desc) ==
                       KOSM_BUS_REG_SVC_DIR_END,
                       "BAR 0 service directory size");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_REG_SVC_DIR_END <= KOSM_BUS_PAGE_SIZE,
                       "BAR 0 service directory inside page 0");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_DOORBELL_BASE +
                       KOSM_BUS_MAX_SERVICES * KOSM_BUS_PAGE_SIZE ==
                       KOSM_BUS_DOORBELL_END,
                       "BAR 0 doorbell pages 1..16");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_DOORBELL_END == KOSM_BUS_MSIX_TABLE_OFFSET,
                       "MSI-X table follows doorbell pages");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_MSIX_TABLE_OFFSET + KOSM_BUS_PAGE_SIZE ==
                       KOSM_BUS_MSIX_PBA_OFFSET,
                       "MSI-X PBA on page 18");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_MSIX_PBA_OFFSET + KOSM_BUS_PAGE_SIZE <= KOSM_BUS_BAR0_SIZE,
                       "MSI-X PBA inside BAR 0");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_BAR0_PAGES * KOSM_BUS_PAGE_SIZE == KOSM_BUS_BAR0_SIZE,
                       "BAR 0 32 pages");

/* BAR 4 slice alignment, contiguity, non-overlap, and ghfs_shm capacity */
KOSM_BUS_STATIC_ASSERT((KOSM_BUS_BAR4_INPUT_OFFSET % KOSM_BUS_PAGE_SIZE) == 0 &&
                       (KOSM_BUS_BAR4_INPUT_SIZE % KOSM_BUS_PAGE_SIZE) == 0,
                       "BAR 4 input slice 16 KiB aligned");
KOSM_BUS_STATIC_ASSERT((KOSM_BUS_BAR4_FS_OFFSET % KOSM_BUS_PAGE_SIZE) == 0 &&
                       (KOSM_BUS_BAR4_FS_SIZE % KOSM_BUS_PAGE_SIZE) == 0,
                       "BAR 4 fs slice 16 KiB aligned");
KOSM_BUS_STATIC_ASSERT((KOSM_BUS_BAR4_VDEC_OFFSET % KOSM_BUS_PAGE_SIZE) == 0 &&
                       (KOSM_BUS_BAR4_VDEC_SIZE % KOSM_BUS_PAGE_SIZE) == 0,
                       "BAR 4 vdec slice 16 KiB aligned");
KOSM_BUS_STATIC_ASSERT((KOSM_BUS_BAR4_STREAM_OFFSET % KOSM_BUS_PAGE_SIZE) == 0 &&
                       (KOSM_BUS_BAR4_STREAM_SIZE % KOSM_BUS_PAGE_SIZE) == 0,
                       "BAR 4 stream slice 16 KiB aligned");
KOSM_BUS_STATIC_ASSERT((KOSM_BUS_BAR4_NET_OFFSET % KOSM_BUS_PAGE_SIZE) == 0 &&
                       (KOSM_BUS_BAR4_NET_SIZE % KOSM_BUS_PAGE_SIZE) == 0,
                       "BAR 4 net slice 16 KiB aligned");
KOSM_BUS_STATIC_ASSERT((KOSM_BUS_BAR4_AUDIO_OFFSET % KOSM_BUS_PAGE_SIZE) == 0 &&
                       (KOSM_BUS_BAR4_AUDIO_SIZE % KOSM_BUS_PAGE_SIZE) == 0,
                       "BAR 4 audio slice 16 KiB aligned");
KOSM_BUS_STATIC_ASSERT((KOSM_BUS_BAR4_ADMIN_OFFSET % KOSM_BUS_PAGE_SIZE) == 0 &&
                       (KOSM_BUS_BAR4_ADMIN_SIZE % KOSM_BUS_PAGE_SIZE) == 0,
                       "BAR 4 admin slice 16 KiB aligned");

KOSM_BUS_STATIC_ASSERT(KOSM_BUS_BAR4_INPUT_OFFSET + KOSM_BUS_BAR4_INPUT_SIZE ==
                       KOSM_BUS_BAR4_FS_OFFSET, "BAR 4 input -> fs");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_BAR4_FS_OFFSET + KOSM_BUS_BAR4_FS_SIZE ==
                       KOSM_BUS_BAR4_VDEC_OFFSET, "BAR 4 fs -> vdec");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_BAR4_VDEC_OFFSET + KOSM_BUS_BAR4_VDEC_SIZE ==
                       KOSM_BUS_BAR4_STREAM_OFFSET, "BAR 4 vdec -> stream");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_BAR4_STREAM_OFFSET + KOSM_BUS_BAR4_STREAM_SIZE ==
                       KOSM_BUS_BAR4_NET_OFFSET, "BAR 4 stream -> net");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_BAR4_NET_OFFSET + KOSM_BUS_BAR4_NET_SIZE ==
                       KOSM_BUS_BAR4_AUDIO_OFFSET, "BAR 4 net -> audio");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_BAR4_AUDIO_OFFSET + KOSM_BUS_BAR4_AUDIO_SIZE ==
                       KOSM_BUS_BAR4_ADMIN_OFFSET, "BAR 4 audio -> admin");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_BAR4_ADMIN_OFFSET + KOSM_BUS_BAR4_ADMIN_SIZE ==
                       KOSM_BUS_BAR4_USED_SIZE, "BAR 4 used total");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_BAR4_USED_SIZE <= KOSM_BUS_BAR4_DEFAULT_SIZE,
                       "BAR 4 slices fit inside 64 MiB default");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_BAR4_FS_SIZE >= KOSM_BUS_GHFS_SHM_MIN_SIZE,
                       "BAR 4 FS slice holds full struct ghfs_shm + 8 MiB jumbo");

/* MSI-X vector table covers 0..31 contiguously without overlap */
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_MSIX_ADMIN + 1u == KOSM_BUS_MSIX_GPU_BASE, "msix admin -> gpu");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_MSIX_GPU_BASE + KOSM_BUS_MSIX_GPU_COUNT ==
                       KOSM_BUS_MSIX_INPUT_BASE, "msix gpu -> input");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_MSIX_INPUT_BASE + KOSM_BUS_MSIX_INPUT_COUNT ==
                       KOSM_BUS_MSIX_FS_BASE, "msix input -> fs");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_MSIX_FS_FSEVENTS >= KOSM_BUS_MSIX_FS_BASE &&
                       KOSM_BUS_MSIX_FS_FSEVENTS < KOSM_BUS_MSIX_FS_BASE + KOSM_BUS_MSIX_FS_COUNT,
                       "msix fs fsevents inside fs range");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_MSIX_FS_BASE + KOSM_BUS_MSIX_FS_COUNT ==
                       KOSM_BUS_MSIX_STREAM_BASE, "msix fs -> stream");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_MSIX_STREAM_BASE + KOSM_BUS_MSIX_STREAM_COUNT ==
                       KOSM_BUS_MSIX_NET_BASE, "msix stream -> net");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_MSIX_NET_RX_BASE == KOSM_BUS_MSIX_NET_BASE &&
                       KOSM_BUS_MSIX_NET_RX_BASE + KOSM_BUS_MSIX_NET_RX_COUNT ==
                       KOSM_BUS_MSIX_NET_TX_BASE &&
                       KOSM_BUS_MSIX_NET_RX_COUNT + KOSM_BUS_MSIX_NET_TX_COUNT ==
                       KOSM_BUS_MSIX_NET_COUNT, "msix net rx/tx partition");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_MSIX_NET_BASE + KOSM_BUS_MSIX_NET_COUNT ==
                       KOSM_BUS_MSIX_AUDIO_BASE, "msix net -> audio");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_MSIX_AUDIO_BASE + KOSM_BUS_MSIX_AUDIO_COUNT ==
                       KOSM_BUS_MSIX_MEMCTRL, "msix audio -> memctrl");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_MSIX_MEMCTRL + 1u == KOSM_BUS_MSIX_RESERVE_BASE,
                       "msix memctrl -> reserve");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_MSIX_RESERVE_BASE + KOSM_BUS_MSIX_RESERVE_COUNT ==
                       KOSM_BUS_MSIX_VECTORS_DEFAULT, "msix total 32 vectors");

/* Input slice sub-layout invariants */
KOSM_BUS_STATIC_ASSERT(KOSM_INPUT_SLICE_HDR_OFFSET == 0u, "input hdr at offset 0");
KOSM_BUS_STATIC_ASSERT(KOSM_INPUT_SLICE_DESC_OFFSET >= sizeof(struct kosm_ring_hdr),
                       "input desc follows ring hdr");
KOSM_BUS_STATIC_ASSERT((KOSM_INPUT_SLICE_CAPACITY & (KOSM_INPUT_SLICE_CAPACITY - 1u)) == 0u,
                       "input capacity power-of-two");
KOSM_BUS_STATIC_ASSERT((uint64_t)KOSM_INPUT_SLICE_DESC_OFFSET +
                       (uint64_t)KOSM_INPUT_SLICE_CAPACITY * KOSM_INPUT_SLICE_ENTRY_SIZE <=
                       KOSM_BUS_BAR4_INPUT_SIZE, "input ring fits in 64 KiB BAR 4 slice");
KOSM_BUS_STATIC_ASSERT(KOSM_INPUT_SVC_STATE_CAPS_OFF + 4u <= 128u, "input svc_state fits");

/* Stream VDEC isolated slice (4 MiB) sub-layout invariants */
KOSM_BUS_STATIC_ASSERT((KOSM_STREAM_VDEC_TX_OFFSET % KOSM_BUS_PAGE_SIZE) == 0u &&
                       (KOSM_STREAM_VDEC_TX_REGION_SIZE % KOSM_BUS_PAGE_SIZE) == 0u &&
                       KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_VDEC_TX_DATA_SIZE ==
                       KOSM_STREAM_VDEC_TX_REGION_SIZE, "vdec tx ring geometry");
KOSM_BUS_STATIC_ASSERT((KOSM_STREAM_VDEC_RX_OFFSET % KOSM_BUS_PAGE_SIZE) == 0u &&
                       (KOSM_STREAM_VDEC_RX_REGION_SIZE % KOSM_BUS_PAGE_SIZE) == 0u &&
                       KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_VDEC_RX_DATA_SIZE ==
                       KOSM_STREAM_VDEC_RX_REGION_SIZE, "vdec rx ring geometry");
KOSM_BUS_STATIC_ASSERT(KOSM_STREAM_VDEC_TX_OFFSET + KOSM_STREAM_VDEC_TX_REGION_SIZE ==
                       KOSM_STREAM_VDEC_RX_OFFSET, "vdec tx -> rx contiguous");
KOSM_BUS_STATIC_ASSERT(KOSM_STREAM_VDEC_RX_OFFSET + KOSM_STREAM_VDEC_RX_REGION_SIZE ==
                       KOSM_STREAM_VDEC_USED_SIZE, "vdec used total");
KOSM_BUS_STATIC_ASSERT((uint64_t)KOSM_STREAM_VDEC_USED_SIZE <= KOSM_BUS_BAR4_VDEC_SIZE,
                       "vdec rings fit inside 4 MiB vdec_shm_fd");

/* Stream shared slice (12 MiB) sub-layout invariants */
KOSM_BUS_STATIC_ASSERT((KOSM_STREAM_AGENT_TX_OFFSET % KOSM_BUS_PAGE_SIZE) == 0u &&
                       KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_AGENT_TX_DATA_SIZE ==
                       KOSM_STREAM_AGENT_TX_REGION_SIZE &&
                       KOSM_STREAM_AGENT_TX_OFFSET + KOSM_STREAM_AGENT_TX_REGION_SIZE ==
                       KOSM_STREAM_AGENT_RX_OFFSET &&
                       KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_AGENT_RX_DATA_SIZE ==
                       KOSM_STREAM_AGENT_RX_REGION_SIZE &&
                       KOSM_STREAM_AGENT_RX_OFFSET + KOSM_STREAM_AGENT_RX_REGION_SIZE ==
                       KOSM_STREAM_CLIPBOARD_TX_OFFSET, "stream agent -> clipboard");
KOSM_BUS_STATIC_ASSERT((KOSM_STREAM_CLIPBOARD_TX_OFFSET % KOSM_BUS_PAGE_SIZE) == 0u &&
                       KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_CLIPBOARD_TX_DATA_SIZE ==
                       KOSM_STREAM_CLIPBOARD_TX_REGION_SIZE &&
                       KOSM_STREAM_CLIPBOARD_TX_OFFSET + KOSM_STREAM_CLIPBOARD_TX_REGION_SIZE ==
                       KOSM_STREAM_CLIPBOARD_RX_OFFSET &&
                       KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_CLIPBOARD_RX_DATA_SIZE ==
                       KOSM_STREAM_CLIPBOARD_RX_REGION_SIZE &&
                       KOSM_STREAM_CLIPBOARD_RX_OFFSET + KOSM_STREAM_CLIPBOARD_RX_REGION_SIZE ==
                       KOSM_STREAM_DROP_TX_OFFSET, "stream clipboard -> drop");
KOSM_BUS_STATIC_ASSERT((KOSM_STREAM_DROP_TX_OFFSET % KOSM_BUS_PAGE_SIZE) == 0u &&
                       KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_DROP_TX_DATA_SIZE ==
                       KOSM_STREAM_DROP_TX_REGION_SIZE &&
                       KOSM_STREAM_DROP_TX_OFFSET + KOSM_STREAM_DROP_TX_REGION_SIZE ==
                       KOSM_STREAM_DROP_RX_OFFSET &&
                       KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_DROP_RX_DATA_SIZE ==
                       KOSM_STREAM_DROP_RX_REGION_SIZE &&
                       KOSM_STREAM_DROP_RX_OFFSET + KOSM_STREAM_DROP_RX_REGION_SIZE ==
                       KOSM_STREAM_APPS_TX_OFFSET, "stream drop -> apps");
KOSM_BUS_STATIC_ASSERT((KOSM_STREAM_APPS_TX_OFFSET % KOSM_BUS_PAGE_SIZE) == 0u &&
                       KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_APPS_TX_DATA_SIZE ==
                       KOSM_STREAM_APPS_TX_REGION_SIZE &&
                       KOSM_STREAM_APPS_TX_OFFSET + KOSM_STREAM_APPS_TX_REGION_SIZE ==
                       KOSM_STREAM_APPS_RX_OFFSET &&
                       KOSM_STREAM_RING_DATA_OFFSET + KOSM_STREAM_APPS_RX_DATA_SIZE ==
                       KOSM_STREAM_APPS_RX_REGION_SIZE &&
                       KOSM_STREAM_APPS_RX_OFFSET + KOSM_STREAM_APPS_RX_REGION_SIZE ==
                       KOSM_STREAM_SHM_USED_SIZE, "stream apps -> used total");
KOSM_BUS_STATIC_ASSERT((uint64_t)KOSM_STREAM_SHM_USED_SIZE <= KOSM_BUS_BAR4_STREAM_SIZE,
                       "stream rings fit inside 12 MiB stream_shm_fd");
KOSM_BUS_STATIC_ASSERT(KOSM_STREAM_STATE_DIRECT_SHM_OFF + 4u <= 128u, "stream svc_state fits");
KOSM_BUS_STATIC_ASSERT(KOSM_STREAM_NUM_QUEUES <= KOSM_BUS_MAX_QUEUES_PER_SVC,
                       "stream queues fit in doorbell page");
KOSM_BUS_STATIC_ASSERT(KOSM_STREAM_CH_COUNT <= KOSM_BUS_MSIX_STREAM_COUNT,
                       "stream channels fit in stream MSI-X range");

/* Service 3 (FS) BAR 4 slice sub-layout invariants */
KOSM_BUS_STATIC_ASSERT((uint64_t)KOSM_FS_GHFS_SHM_SIZE == KOSM_BUS_GHFS_SHM_MIN_SIZE,
                       "fs ghfs_shm size matches minimum");
KOSM_BUS_STATIC_ASSERT(KOSM_FS_GHFS_HDR_OFF + KOSM_BUS_PAGE_SIZE == KOSM_FS_GHFS_INVAL_PATHS_OFF,
                       "ghfs hdr -> inval_paths");
KOSM_BUS_STATIC_ASSERT(KOSM_FS_GHFS_INVAL_PATHS_OFF + KOSM_FS_INVAL_RING * KOSM_FS_INVAL_PATH_MAX ==
                       KOSM_FS_GHFS_NOTIFY_BUFS_OFF, "ghfs inval_paths -> notify_bufs");
KOSM_BUS_STATIC_ASSERT(KOSM_FS_GHFS_NOTIFY_BUFS_OFF + KOSM_FS_NOTIFY_RING * KOSM_FS_NOTIFY_BYTES ==
                       KOSM_FS_GHFS_SLOTS_OFF, "ghfs notify_bufs -> slots");
KOSM_BUS_STATIC_ASSERT(KOSM_FS_GHFS_SLOTS_OFF + KOSM_FS_DEPTH * KOSM_FS_SLOT_BYTES ==
                       KOSM_FS_GHFS_JUMBO_OFF, "ghfs slots -> jumbo");
KOSM_BUS_STATIC_ASSERT(KOSM_FS_GHFS_JUMBO_OFF + KOSM_FS_JUMBO_BYTES == KOSM_FS_GHFS_SHM_SIZE,
                       "ghfs jumbo -> shm end");
KOSM_BUS_STATIC_ASSERT(KOSM_FS_GHFS_SHM_SIZE <= KOSM_FS_CTRL_OFF,
                       "fs ctrl page does not overlap ghfs_shm");
KOSM_BUS_STATIC_ASSERT((KOSM_FS_CTRL_OFF % KOSM_BUS_PAGE_SIZE) == 0u &&
                       (KOSM_FS_REQ_RING_OFF % KOSM_BUS_PAGE_SIZE) == 0u &&
                       (KOSM_FS_REP_RING_OFF % KOSM_BUS_PAGE_SIZE) == 0u &&
                       (KOSM_FS_NOTIFY_RING_OFF % KOSM_BUS_PAGE_SIZE) == 0u,
                       "fs ctrl and rings 16 KiB aligned");
KOSM_BUS_STATIC_ASSERT(KOSM_FS_CTRL_OFF + KOSM_BUS_PAGE_SIZE == KOSM_FS_REQ_RING_OFF &&
                       KOSM_FS_REQ_RING_OFF + KOSM_FS_RING_REGION_SIZE == KOSM_FS_REP_RING_OFF &&
                       KOSM_FS_REP_RING_OFF + KOSM_FS_RING_REGION_SIZE == KOSM_FS_NOTIFY_RING_OFF,
                       "fs ctrl/req/rep/notify contiguous");
KOSM_BUS_STATIC_ASSERT((uint64_t)KOSM_FS_NOTIFY_RING_OFF + KOSM_FS_RING_REGION_SIZE <=
                       KOSM_BUS_BAR4_FS_SIZE, "fs rings fit inside 26 MiB BAR 4 slice");
KOSM_BUS_STATIC_ASSERT(KOSM_FS_RING_DESC_OFF >= sizeof(struct kosm_ring_hdr),
                       "fs ring descs follow kosm_ring_hdr");
KOSM_BUS_STATIC_ASSERT((KOSM_FS_RING_CAPACITY & (KOSM_FS_RING_CAPACITY - 1u)) == 0u,
                       "fs ring capacity power-of-two");
KOSM_BUS_STATIC_ASSERT(KOSM_FS_RING_DESC_OFF + KOSM_FS_RING_CAPACITY * sizeof(struct kosm_fs_req_desc) <=
                       KOSM_FS_RING_REGION_SIZE, "fs req ring fits 16 KiB");
KOSM_BUS_STATIC_ASSERT(KOSM_FS_RING_DESC_OFF + KOSM_FS_RING_CAPACITY * sizeof(struct kosm_fs_rep_desc) <=
                       KOSM_FS_RING_REGION_SIZE, "fs rep ring fits 16 KiB");
KOSM_BUS_STATIC_ASSERT(KOSM_FS_RING_DESC_OFF + KOSM_FS_RING_CAPACITY * sizeof(struct kosm_fs_notify_desc) <=
                       KOSM_FS_RING_REGION_SIZE, "fs notify ring fits 16 KiB");
KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_fs_ctrl_header) <= KOSM_BUS_PAGE_SIZE,
                       "fs ctrl header fits page");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_MSIX_FS_REP == KOSM_BUS_MSIX_FS_BASE &&
                       KOSM_BUS_MSIX_FS_NOTIFY == KOSM_BUS_MSIX_FS_BASE + 2u,
                       "fs msix vectors");

/* Service 5 (Net) BAR 4 slice sub-layout invariants */
KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_net_header) <= KOSM_BUS_PAGE_SIZE,
                       "net header fits page 0");
KOSM_BUS_STATIC_ASSERT(KOSM_NET_HDR_OFF + KOSM_BUS_PAGE_SIZE == KOSM_NET_RINGS_BASE_OFF,
                       "net hdr -> rings");
KOSM_BUS_STATIC_ASSERT(KOSM_NET_RINGS_BASE_OFF +
                       KOSM_NET_MAX_DOORBELL_QUEUES * KOSM_NET_RING_REGION_SIZE ==
                       KOSM_NET_ARENAS_BASE_OFF, "net rings -> arenas");
KOSM_BUS_STATIC_ASSERT(KOSM_NET_RING_CTRL_OFF == sizeof(struct kosm_ring_hdr) &&
                       KOSM_NET_RING_DESC_OFF == KOSM_NET_RING_CTRL_OFF + sizeof(struct kosm_net_ring_ctrl),
                       "net ring ctrl and desc layout");
KOSM_BUS_STATIC_ASSERT((KOSM_NET_RING_ENTRIES & (KOSM_NET_RING_ENTRIES - 1u)) == 0u,
                       "net ring entries power-of-two");
KOSM_BUS_STATIC_ASSERT(KOSM_NET_RING_DESC_OFF +
                       KOSM_NET_RING_ENTRIES * sizeof(struct kosm_net_desc) <=
                       KOSM_NET_RING_REGION_SIZE, "net ring fits 32 KiB");
KOSM_BUS_STATIC_ASSERT((KOSM_NET_ARENAS_BASE_OFF % KOSM_BUS_PAGE_SIZE) == 0u &&
                       (KOSM_NET_ARENA_SIZE_1Q % KOSM_BUS_PAGE_SIZE) == 0u &&
                       (KOSM_NET_ARENA_SIZE_2Q % KOSM_BUS_PAGE_SIZE) == 0u &&
                       (KOSM_NET_ARENA_SIZE_3Q % KOSM_BUS_PAGE_SIZE) == 0u &&
                       (KOSM_NET_ARENA_SIZE_4Q % KOSM_BUS_PAGE_SIZE) == 0u,
                       "net arenas 16 KiB aligned");
KOSM_BUS_STATIC_ASSERT(2u * KOSM_NET_ARENA_SIZE_1Q == KOSM_NET_ARENAS_TOTAL_SIZE &&
                       4u * KOSM_NET_ARENA_SIZE_2Q == KOSM_NET_ARENAS_TOTAL_SIZE &&
                       6u * KOSM_NET_ARENA_SIZE_3Q == KOSM_NET_ARENAS_TOTAL_SIZE &&
                       8u * KOSM_NET_ARENA_SIZE_4Q == KOSM_NET_ARENAS_TOTAL_SIZE,
                       "net arena partition sums match 15 MiB");
KOSM_BUS_STATIC_ASSERT((uint64_t)KOSM_NET_ARENAS_BASE_OFF + KOSM_NET_ARENAS_TOTAL_SIZE <=
                       KOSM_BUS_BAR4_NET_SIZE, "net slice fits inside 16 MiB BAR 4 slice");

/* Service 6 (Audio) BAR 4 slice sub-layout invariants */
KOSM_BUS_STATIC_ASSERT(sizeof(struct kosm_audio_header) <= KOSM_BUS_PAGE_SIZE,
                       "audio header fits page 0");
KOSM_BUS_STATIC_ASSERT((KOSM_AUDIO_PLAYBACK_RING_OFF % KOSM_BUS_PAGE_SIZE) == 0u &&
                       (KOSM_AUDIO_CAPTURE_RING_OFF % KOSM_BUS_PAGE_SIZE) == 0u,
                       "audio rings 16 KiB aligned");
KOSM_BUS_STATIC_ASSERT(KOSM_AUDIO_HDR_OFF + KOSM_BUS_PAGE_SIZE <= KOSM_AUDIO_PLAYBACK_RING_OFF,
                       "audio hdr does not overlap playback ring");
KOSM_BUS_STATIC_ASSERT(KOSM_AUDIO_RING_DATA_OFF >= sizeof(struct kosm_ring_hdr) &&
                       (KOSM_AUDIO_RING_DATA_OFF % KOSM_BUS_PAGE_SIZE) == 0u,
                       "audio ring data follows kosm_ring_hdr");
KOSM_BUS_STATIC_ASSERT((KOSM_AUDIO_PLAYBACK_RING_CAP & (KOSM_AUDIO_PLAYBACK_RING_CAP - 1u)) == 0u &&
                       (KOSM_AUDIO_CAPTURE_RING_CAP & (KOSM_AUDIO_CAPTURE_RING_CAP - 1u)) == 0u,
                       "audio ring capacities power-of-two");
KOSM_BUS_STATIC_ASSERT(KOSM_AUDIO_RING_DATA_OFF + KOSM_AUDIO_PLAYBACK_RING_CAP ==
                       KOSM_AUDIO_PLAYBACK_REGION_SIZE &&
                       KOSM_AUDIO_RING_DATA_OFF + KOSM_AUDIO_CAPTURE_RING_CAP ==
                       KOSM_AUDIO_CAPTURE_REGION_SIZE, "audio ring region sizes");
KOSM_BUS_STATIC_ASSERT(KOSM_AUDIO_PLAYBACK_RING_OFF + KOSM_AUDIO_PLAYBACK_REGION_SIZE <=
                       KOSM_AUDIO_CAPTURE_RING_OFF,
                       "audio playback ring does not overlap capture ring");
KOSM_BUS_STATIC_ASSERT((uint64_t)KOSM_AUDIO_CAPTURE_RING_OFF + KOSM_AUDIO_CAPTURE_REGION_SIZE <=
                       KOSM_BUS_BAR4_AUDIO_SIZE,
                       "audio rings fit inside 2 MiB BAR 4 slice");
KOSM_BUS_STATIC_ASSERT(KOSM_BUS_MSIX_AUDIO_PLAYBACK == KOSM_BUS_MSIX_AUDIO_BASE &&
                       KOSM_BUS_MSIX_AUDIO_CAPTURE == KOSM_BUS_MSIX_AUDIO_BASE + 1u,
                       "audio msix vectors");

#ifdef __cplusplus
}
#endif

#endif /* KOSM_BUS_PROTO_H */
