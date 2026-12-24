/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0 OR MIT
 *
 * Kosm-Bus v1.0 wire ABI definitions for Kosm-FS (Service 3),
 * Kosm-Net (Service 5), and Kosm-Audio (Service 6).
 *
 * Included automatically by kosm_bus_proto.h inside its extern "C" block.
 * Mirrors shared/kosm-bus-proto/src/services.rs byte-for-byte.
 */

#pragma once

#ifndef KOSM_BUS_PROTO_H
#error "Include kosm_bus_proto.h instead of kosm_bus_proto_services.h directly"
#endif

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

/* Geometry mirrors of mac/fsd/src/wire.h (struct ghfs_shm) */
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
	uint8_t  reserved[136];                     /* [0] is between a VMM and its net helper; not for drivers */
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
 * Service 3 (FS), Service 5 (Net), and Service 6 (Audio) Layout Invariants
 * ------------------------------------------------------------------------ */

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
