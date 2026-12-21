/* SPDX-License-Identifier: GPL-2.0-or-later */
/* Native-endian FUSE framing between host and guesthouse-fsd.
 *
 * In shared-memory ring mode (--shm):
 * - FD GHFS_SHM_FD (3): guest-visible data-plane transfer slab (struct ghfs_shm).
 *   guesthouse-fsd maps only [GHFS_DATA_SHM_OFF .. sizeof(struct ghfs_shm)) as
 *   struct ghfs_data_shm and snapshots every incoming request once into a
 *   private buffer before inspecting any field.
 * - FD GHFS_CTRL_FD (4): host-private control & FSEvents invalidation slab
 *   (struct ghfs_ctrl_shm), NEVER mapped into guest memory or BAR 4.
 * - Two private pipes carry 24-byte struct ghfs_doorbell descriptors.
 * Legacy pipe mode (no --shm) keeps the original stream framing for offline
 * tests and standalone tooling. */
#pragma once

#include <stddef.h>
#include <stdint.h>
#include "standard-headers/linux/fuse.h"

#define FS_DEPTH 32
#define GHFS_WORKERS 8
#define GHFS_MAX_CACHE_MS 5000
/* FUSE negotiates pages, not bytes. Support up to 64 KiB guest pages. */
#define GHFS_MAX_PAGES 128
#define MAX_READ (GHFS_MAX_PAGES * 64 * 1024)
#define GHFS_MAX_WRITE (256 * 1024)

/* Shared-memory transfer ring geometry (all sections 16 KiB host-page aligned). */
#define GHFS_SHM_FD 3
#define GHFS_CTRL_FD 4
#define GHFS_SHM_MAGIC 0x4b4f534d46533032ULL /* "KOSMFS02" */
#define GHFS_SHM_VERSION 2U
#define GHFS_PAGE_ALIGN (16 * 1024)

/* Each slot holds a full 512 KiB 4K-page read reply + header (or 256 KiB write
 * request + header). Stride is 528 KiB (33 x 16 KiB). */
#define GHFS_SLOT_MAX_READ (512 * 1024)
#define GHFS_SLOT_BYTES (528 * 1024)
/* Lazy-faulted jumbo reply buffer for 64 KiB-page guests (>512 KiB, <=8 MiB).
 * Untouched (0 bytes RSS) on 4 KiB-page guests. */
#define GHFS_JUMBO_BYTES (MAX_READ + GHFS_PAGE_ALIGN)

/* Bounded host->fsd FSEvents path ring and fsd->QEMU FUSE_NOTIFY ring. */
#define GHFS_INVAL_RING 64
#define GHFS_INVAL_PATH_MAX 1024
#define GHFS_NOTIFY_RING 64
#define GHFS_NOTIFY_BYTES 512

struct ghfs_request {
    struct fuse_in_header h;
    uint64_t args[(sizeof(struct fuse_write_in) + GHFS_MAX_WRITE) / sizeof(uint64_t)];
};

struct ghfs_reply {
    struct fuse_out_header h;
    uint8_t data[MAX_READ];
};

enum ghfs_db_kind {
    GHFS_DB_REQ    = 1, /* Host -> fsd: FUSE request in data_shm->slots[slot] */
    GHFS_DB_REP    = 2, /* fsd -> Host: FUSE reply in data_shm->slots[slot] (or jumbo) */
    GHFS_DB_INVAL  = 3, /* Host -> fsd: host FSEvents change in ctrl_shm->inval_paths[slot] */
    GHFS_DB_NOTIFY = 4, /* fsd -> Host: FUSE_NOTIFY_* frame in data_shm->notify_bufs[slot] */
};

#define GHFS_DB_FLAG_JUMBO      (1u << 0) /* Reply stored in shm->jumbo */
#define GHFS_DB_FLAG_FORGET     (1u << 1) /* FUSE_FORGET / BATCH_FORGET */
#define GHFS_DB_FLAG_FULL_INVAL (1u << 2) /* Root / MustScanSubDirs invalidation */
#define GHFS_DB_FLAG_REMOVED    (1u << 3) /* Host deleted or renamed entry */

struct ghfs_doorbell {
    uint64_t token;  /* Correlation token (REQ/REP), host_epoch (INVAL), or seq (NOTIFY) */
    uint32_t len;    /* Byte length of FUSE frame (REQ/REP/NOTIFY) or path len (INVAL) */
    int32_t  error;  /* 0 or negative Linux errno (REP), positive fuse_notify_code (NOTIFY) */
    uint16_t slot;   /* Slot index in slots[] / inval_paths[] / notify_bufs[] */
    uint8_t  kind;   /* enum ghfs_db_kind */
    uint8_t  flags;  /* GHFS_DB_FLAG_* */
    uint32_t aux;    /* Reply capacity hint (REQ) or watch flags (INVAL) */
};

struct ghfs_shm_header {
    uint64_t magic;
    uint32_t version;
    uint32_t depth;
    uint32_t slot_bytes;
    uint32_t jumbo_bytes;
    uint64_t host_epoch;      /* Atomic: bumped by host watcher on every FSEvents batch */
    uint64_t fsd_epoch;       /* Atomic: latest host_epoch processed by fsd */
    uint64_t inval_consumed;  /* Atomic: number of GHFS_DB_INVAL slots consumed by fsd */
    uint64_t inval_dropped;   /* Atomic: dropped host events (coalesced into full inval) */
    uint64_t notify_consumed; /* Atomic: number of GHFS_DB_NOTIFY slots consumed by QEMU */
    uint64_t notify_emitted;  /* Atomic: total FUSE_NOTIFY_* frames emitted by fsd */
    uint64_t notify_dropped;  /* Atomic: notify frames dropped due to full notify ring */
};

struct ghfs_shm_slot {
    uint8_t data[GHFS_SLOT_BYTES];
};

/* Host-private control and FSEvents invalidation slab (FD GHFS_CTRL_FD).
 * Never mapped into guest RAM or BAR 4. */
struct ghfs_ctrl_shm {
    union {
        struct ghfs_shm_header hdr;
        uint8_t pad[GHFS_PAGE_ALIGN];
    };
    char inval_paths[GHFS_INVAL_RING][GHFS_INVAL_PATH_MAX];
};

#define GHFS_DATA_SHM_OFF (GHFS_PAGE_ALIGN + GHFS_INVAL_RING * GHFS_INVAL_PATH_MAX)

/* Data-plane view mapped by guesthouse-fsd from GHFS_SHM_FD at GHFS_DATA_SHM_OFF. */
struct ghfs_data_shm {
    uint8_t notify_bufs[GHFS_NOTIFY_RING][GHFS_NOTIFY_BYTES];
    struct ghfs_shm_slot slots[FS_DEPTH];
    uint8_t jumbo[GHFS_JUMBO_BYTES];
};

/* Full BAR-4 guest-visible data slab (FD GHFS_SHM_FD). The leading 80 KiB
 * stays reserved so notify_bufs/slots/jumbo keep their BAR-4 offsets while
 * carrying zero host control metadata or FSEvents paths. */
struct ghfs_shm {
    uint8_t reserved_hdr[GHFS_PAGE_ALIGN];
    uint8_t reserved_inval[GHFS_INVAL_RING * GHFS_INVAL_PATH_MAX];
    uint8_t notify_bufs[GHFS_NOTIFY_RING][GHFS_NOTIFY_BYTES];
    struct ghfs_shm_slot slots[FS_DEPTH];
    uint8_t jumbo[GHFS_JUMBO_BYTES];
};

_Static_assert(sizeof(struct ghfs_doorbell) == 24, "doorbell must stay 24 bytes");
_Static_assert(sizeof(struct ghfs_shm_header) <= GHFS_PAGE_ALIGN, "header exceeds one page");
_Static_assert(sizeof(struct ghfs_ctrl_shm) == GHFS_DATA_SHM_OFF,
               "ctrl shm must match reserved prefix size");
_Static_assert(sizeof(struct ghfs_ctrl_shm) % GHFS_PAGE_ALIGN == 0,
               "ctrl shm size must be a multiple of 16 KiB");
_Static_assert(GHFS_DATA_SHM_OFF % GHFS_PAGE_ALIGN == 0,
               "data shm offset must be a multiple of 16 KiB");
_Static_assert(offsetof(struct ghfs_shm, notify_bufs) == GHFS_DATA_SHM_OFF,
               "notify_bufs offset must stay at +80 KiB");
_Static_assert(offsetof(struct ghfs_shm, slots) - GHFS_DATA_SHM_OFF ==
               offsetof(struct ghfs_data_shm, slots),
               "slots offset mismatch between ghfs_shm and ghfs_data_shm");
_Static_assert(offsetof(struct ghfs_shm, jumbo) - GHFS_DATA_SHM_OFF ==
               offsetof(struct ghfs_data_shm, jumbo),
               "jumbo offset mismatch between ghfs_shm and ghfs_data_shm");
_Static_assert(GHFS_DATA_SHM_OFF + sizeof(struct ghfs_data_shm) == sizeof(struct ghfs_shm),
               "ghfs_data_shm must span exact tail of ghfs_shm");
_Static_assert(sizeof(struct ghfs_request) <= GHFS_SLOT_BYTES, "request exceeds slot buffer");
_Static_assert(sizeof(struct fuse_out_header) + GHFS_SLOT_MAX_READ <= GHFS_SLOT_BYTES,
               "512 KiB read reply exceeds slot buffer");
_Static_assert(sizeof(struct fuse_out_header) + MAX_READ <= GHFS_JUMBO_BYTES,
               "8 MiB jumbo reply exceeds jumbo buffer");
_Static_assert(sizeof(struct ghfs_shm) % GHFS_PAGE_ALIGN == 0,
               "shm size must be a multiple of 16 KiB");
