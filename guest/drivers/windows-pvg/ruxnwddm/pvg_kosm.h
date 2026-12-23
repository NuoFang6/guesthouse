// SPDX-License-Identifier: GPL-2.0-only OR MIT
//
// Kosmodrom (the BAR 4 metal-4 bypass transport) for ruxnwddm: shared structs,
// BAR 4 registers, boot contiguous slab pool, and internal declarations split
// across pvg_kosm.c (device/kring/pool/DPC/reaper), pvg_kosm_ctx.c (contexts,
// regions, user mappings, escapes), and pvg_kosm_wait.c (waits & KEVENT binds).

#ifndef RUXNWDDM_PVG_KOSM_H
#define RUXNWDDM_PVG_KOSM_H

#include "pvg.h"
#include "kosm_protocol.h"

// Align x up to a power-of-two boundary a.
#define KOSM_ALIGN_UP(x, a)	(((ULONG64)(x) + ((ULONG64)(a) - 1ULL)) & ~((ULONG64)(a) - 1ULL))

// BAR 4 layout (pvg-fwd): page 0 doorbell, page 1 control registers.
#define KOSM_BAR_PAGE		0x4000u
#define KOSM_BAR_BYTES		(2u * KOSM_BAR_PAGE)
#define KOSM_REG_ID		(KOSM_BAR_PAGE + 0x00u)
#define KOSM_REG_KBLOCK		(KOSM_BAR_PAGE + 0x08u)
#define KOSM_REG_KBLOCK_SIZE	(KOSM_BAR_PAGE + 0x10u)
#define KOSM_REG_DEVPAGE	(KOSM_BAR_PAGE + 0x18u)
#define KOSM_REG_SETUP		(KOSM_BAR_PAGE + 0x20u)
#define KOSM_REG_STATUS		(KOSM_BAR_PAGE + 0x28u)
#define KOSM_ID_VALUE		0x424b4b52u	// "RKKB"
#define KOSM_STATUS_READY	1u
#define KOSM_STATUS_SET		2u
#define KOSM_STATUS_GONE	4u

// Kernel block: kosm_kernel_block struct followed by the 16 KiB kernel ring.
#define KOSM_KRING_OFFSET	((ULONG)KOSM_ALIGN_UP(KOSM_KERNEL_BLOCK_MOST, KOSM_HOST_PAGE))
#define KOSM_KRING_SIZE		KOSM_HOST_PAGE
#define KOSM_KBLOCK_BYTES	(KOSM_KRING_OFFSET + KOSM_KRING_SIZE)

// Context & region limits matching linux-pvg.
#define KOSM_REGIONS		2048u
#define KOSM_REGION_MOST	(256u << 20)
#define KOSM_GATES		64u
#define KOSM_SURFACE_FORMAT	80u	// MTLPixelFormatBGRA8Unorm
#define KOSM_SURFACE_FORMAT_RGB10 90u
#define KOSM_SURFACE_FORMAT_BGR10 94u
#define KOSM_SURFACE_FORMAT_F16	115u	// MTLPixelFormatRGBA16Float
#define KOSM_WAIT_KINDS		5u
#define KOSM_MAGIC_WAIT_MS	2000u
#define KOSM_ROOM_WAIT_MS	5000u
#define KOSM_REAP_MS		100u

// Boot-time contiguous slab pool defaults for KOSM_REGION_GUEST.
#define KOSM_POOL_DEFAULT_MIB	512u
#define KOSM_POOL_MAX_MIB	2048u
#define KOSM_SLAB_BYTES		(64u << 20)
#define KOSM_SLAB_FALLBACK	(16u << 20)
#define KOSM_MAX_SLABS		32u
#define KOSM_SLAB_PAGES_MAX	(KOSM_SLAB_BYTES / KOSM_HOST_PAGE)	// 4096
#define KOSM_SLAB_WORDS		(KOSM_SLAB_PAGES_MAX / 32u)		// 128

#define KOSM_MMIO_READ32(base, off) \
	READ_REGISTER_ULONG((volatile ULONG *)((volatile UCHAR *)(base) + (off)))
#define KOSM_MMIO_WRITE32(base, off, v) \
	WRITE_REGISTER_ULONG((volatile ULONG *)((volatile UCHAR *)(base) + (off)), (ULONG)(v))
#define KOSM_MMIO_WRITE64(base, off, v) \
	WRITE_REGISTER_ULONG64((volatile ULONG64 *)((volatile UCHAR *)(base) + (off)), (ULONG64)(v))

typedef struct _RUXNWDDM_KOSM RUXNWDDM_KOSM;
typedef struct _RUXNWDDM_KOSM_CTX RUXNWDDM_KOSM_CTX;

typedef struct _RUXNWDDM_KOSM_SLAB {
	RUXNWDDM_PAGES mem;
	ULONG pages;
	ULONG free_pages;
	ULONG bitmap[KOSM_SLAB_WORDS];
} RUXNWDDM_KOSM_SLAB;

typedef struct _RUXNWDDM_KOSM_REGION {
	LIST_ENTRY reap_link;
	BOOLEAN on_reap;
	ULONG id;
	ULONG serial;
	ULONG64 free_seq;
	ULONG64 size;
	ULONG kind;
	ULONG flags;
	volatile LONG refs;
	RUXNWDDM_KOSM_CTX *ctx;
	// KOSM_REGION_GUEST: either a slice of slab[slab_idx] or standalone direct alloc.
	INT slab_idx;
	ULONG slab_first_page;
	ULONG slab_pages;
	RUXNWDDM_PAGES direct;
	// KOSM_REGION_PAGES: MDL owning scattered 16 KiB chunks and contiguous piece table.
	PMDL pages_mdl;
	RUXNWDDM_PAGES pieces_table;
	ULONG piece_count;
	PMDL mdl;
	PVOID user_va;
	PHYSICAL_ADDRESS phys;
	// KOSM_REGION_SURFACE: kernel hold on the surface it lies over.
	struct pvg_surface *surface;
} RUXNWDDM_KOSM_REGION;

typedef struct _RUXNWDDM_KOSM_BIND {
	LIST_ENTRY link;
	PKEVENT event;
	ULONG what;
	ULONG index;
	ULONG64 value;
} RUXNWDDM_KOSM_BIND;

struct _RUXNWDDM_KOSM_CTX {
	LIST_ENTRY reap_link;
	BOOLEAN on_reap;
	BOOLEAN closed;
	RUXNWDDM_KOSM *kosm;
	RUXNWDDM_LOCK lock;
	KSPIN_LOCK wait_lock;
	LIST_ENTRY waiter_list;
	ULONG index;
	ULONG open_serial;
	ULONG queues;
	ULONG events_count;
	ULONG events_offset;
	ULONG64 block_size;
	ULONG64 frees;
	volatile LONG refs;
	ULONG waiters[KOSM_WAIT_KINDS];
	LIST_ENTRY binds;
	LIST_ENTRY close_link;
	ULONG bind_queue_count;
	ULONG bind_event_count;
	ULONG reaping;
	PEPROCESS process;
	// Either a contiguous block with a temporary user MDL, or an owning
	// MDL shared by both mappings and a kernel-only table for the helper.
	RUXNWDDM_PAGES block;
	PMDL block_mdl;
	PMDL block_pages;
	RUXNWDDM_PAGES block_table;
	ULONG block_pieces;
	PVOID block_va;
	PMDL dev_mdl;
	PVOID dev_va;
	PMDL db_mdl;
	PVOID db_va;
	struct kosm_ctx_header *hdr;
	volatile struct kosm_kernel_ctx *kctx;
	RUXNWDDM_KOSM_REGION *regions[KOSM_REGIONS];
};

typedef struct _RUXNWDDM_KOSM_COUNTS {
	ULONG64 irqs;
	ULONG64 woken;
	ULONG64 waits;
	ULONG64 slept;
	ULONG64 timeouts;
	ULONG64 doorbells;
	ULONG64 regions;
	ULONG64 region_bytes;
	ULONG64 region_fails;
	ULONG64 kring_records;
	ULONG64 kring_room_waits;
	ULONG64 event_binds;
	ULONG64 event_signalled;
	ULONG64 shows;
	ULONG64 shown;
	ULONG64 shows_failed;
	ULONG64 shows_refused;
	ULONG64 cursor_records;
	ULONG64 mode_lists;
	ULONG64 owned_shows;
	ULONG64 owned_regions;
	ULONG64 owned_fp16_regions;
	ULONG64 owned_fp16_shows;
	ULONG64 standard_fp16_shows;
} RUXNWDDM_KOSM_COUNTS;

struct _RUXNWDDM_KOSM {
	RUXNWDDM_ADAPTER *adapter;
	volatile UCHAR *bar;
	PHYSICAL_ADDRESS doorbell_phys;
	RUXNWDDM_PAGES dev_pages;
	RUXNWDDM_PAGES kb_pages;
	volatile struct kosm_device_page *dev;
	volatile struct kosm_kernel_block *kb;
	UCHAR *kring;
	ULONG helper_version;
	ULONG helper_epoch;
	BOOLEAN pages_enabled;
	ULONG open_serial;
	ULONG region_serial;
	volatile LONG gone;
	volatile LONG stopping;
	volatile LONG irq_pending;

	KSPIN_LOCK ctx_lock;
	KSPIN_LOCK reap_lock;
	KSPIN_LOCK counts_lock;
	RUXNWDDM_LOCK lock;
	RUXNWDDM_LOCK kring_lock;
	RUXNWDDM_LOCK pool_lock;

	ULONG64 kring_head;
	ULONG64 kring_tail;
	ULONG used[KOSM_MAX_CONTEXTS / 32u];
	RUXNWDDM_KOSM_CTX *ctx[KOSM_MAX_CONTEXTS];

	LIST_ENTRY reap_regions;
	LIST_ENTRY reap_ctxs;
	LIST_ENTRY pending_closes;
	PIO_WORKITEM reap_item;
	volatile LONG reap_busy;
	KEVENT reap_idle;
	KTIMER reap_timer;
	KDPC reap_dpc;

	RUXNWDDM_KOSM_SLAB slabs[KOSM_MAX_SLABS];
	ULONG slab_count;
	ULONG64 pool_bytes;
	ULONG64 pool_used_bytes;
	RUXNWDDM_KOSM_COUNTS counts;

	// The surfaces' lock (pvg.h) protects registrations across adapter starts, including free_seq.
	BOOLEAN surfaces_enabled;
	RTL_BITMAP surface_bitmap;
	ULONG surface_ids[KOSM_SURFACES_MOST / 32u];
	LIST_ENTRY registered_surfaces;
	volatile LONG registered_count;
	volatile LONG dying_count;
	ULONG64 surfaces_made;
	ULONG64 surface_frees;
	ULONG64 surface_acks;

	// Direct display over the kernel ring (pvg_kosm_display.c).
	BOOLEAN display;
	BOOLEAN display_all;
	volatile LONG display_taken;
	ULONG64 show_seq;
	ULONG64 show_done;
	ULONG64 show_refused;
	ULONG modes_seq;
	volatile LONG modes_pending;
	RUXNWDDM_LOCK display_lock;
	RUXNWDDM_LOCK cursor_lock;
	RUXNWDDM_PAGES cursor_glyph;
};

// pvg_kosm.c
NTSTATUS kosm_start(RUXNWDDM_ADAPTER *a);
void kosm_stop(RUXNWDDM_ADAPTER *a);
void kosm_irq(RUXNWDDM_KOSM *kosm);
void kosm_dpc(RUXNWDDM_KOSM *kosm);
BOOLEAN kosm_helper_departed(RUXNWDDM_KOSM *kosm);
BOOLEAN kosm_helper_gone(RUXNWDDM_KOSM *kosm);
void kosm_ring_doorbell(RUXNWDDM_KOSM *kosm);
NTSTATUS kosm_kring_try_put(RUXNWDDM_KOSM *kosm, const void *record, ULONG bytes);
NTSTATUS kosm_kring_put(RUXNWDDM_KOSM *kosm, const void *record, ULONG bytes);
NTSTATUS kosm_pool_alloc(RUXNWDDM_KOSM *kosm, ULONG64 size, INT *slab_idx,
			 ULONG *first_page, ULONG *pages, RUXNWDDM_PAGES *direct,
			 PVOID *va_out, PHYSICAL_ADDRESS *phys_out);
void kosm_pool_free(RUXNWDDM_KOSM *kosm, INT slab_idx, ULONG first_page,
		    ULONG pages, RUXNWDDM_PAGES *direct);
void kosm_reap_add_region(RUXNWDDM_KOSM *kosm, RUXNWDDM_KOSM_REGION *region);
void kosm_reap_add_ctx(RUXNWDDM_KOSM *kosm, RUXNWDDM_KOSM_CTX *ctx);
void kosm_reap_add_pending_close(RUXNWDDM_KOSM *kosm, RUXNWDDM_KOSM_CTX *ctx);
void kosm_count_add(RUXNWDDM_KOSM *kosm, ULONG64 *counter, LONG64 delta);

// pvg_kosm_surface.c
ULONG kosm_scanout_pitch(const RUXNWDDM_ADAPTER *a, ULONG width, ULONG height, ULONG format);
ULONG kosm_surface_format(const struct pvg_surface *surface);
void kosm_surfaces_init(RUXNWDDM_KOSM *kosm);
NTSTATUS kosm_surface_mapping(RUXNWDDM_KOSM *kosm, struct pvg_surface *surface,
			      ULONG view_format, BOOLEAN for_region, ULONG *mapping);
void kosm_surface_retire(struct pvg_surface *surface);
BOOLEAN kosm_surfaces_reap(RUXNWDDM_KOSM *kosm);
void kosm_reap_schedule(RUXNWDDM_KOSM *kosm);

// pvg_kosm_display.c
void kosm_display_init(RUXNWDDM_KOSM *kosm);
void kosm_display_dpc(RUXNWDDM_KOSM *kosm);

// pvg_kosm_ctx.c
BOOLEAN kosm_quiesce_surface_regions(RUXNWDDM_KOSM *kosm);
void kosm_ctx_hold(RUXNWDDM_KOSM_CTX *ctx);
void kosm_ctx_drop(RUXNWDDM_KOSM_CTX *ctx);
void kosm_region_hold(RUXNWDDM_KOSM_REGION *region);
void kosm_region_drop(RUXNWDDM_KOSM_REGION *region);
NTSTATUS kosm_escape(RUXNWDDM_ADAPTER *a, RUXNWDDM_DEVICE *dev, void *data, UINT size);
void kosm_device_close(RUXNWDDM_DEVICE *dev);

// pvg_kosm_wait.c
void kosm_ctx_wait_bits_locked(RUXNWDDM_KOSM_CTX *ctx);
void kosm_ctx_wake(RUXNWDDM_KOSM_CTX *ctx, BOOLEAN force_error);
NTSTATUS kosm_wait_escape(RUXNWDDM_KOSM_CTX *ctx, struct ruxnwddm_escape_kosm_wait *req);
NTSTATUS kosm_event_bind_escape(RUXNWDDM_KOSM_CTX *ctx,
				struct ruxnwddm_escape_kosm_event_bind *req);

// pvg_kosm_pages.c
NTSTATUS kosm_pages_table(PMDL mdl, ULONG64 size, RUXNWDDM_PAGES *table, ULONG *pieces);
NTSTATUS kosm_pages_alloc(ULONG64 size, MEMORY_CACHING_TYPE cache, PMDL *mdl_out,
			  RUXNWDDM_PAGES *table_out, ULONG *pieces_out);
NTSTATUS kosm_pages_map_user(PMDL mdl, MEMORY_CACHING_TYPE cache, PVOID *user_out);
void kosm_pages_unmap_user(PMDL mdl, PVOID *user, PEPROCESS owner);
void kosm_pages_free(PMDL *mdl, RUXNWDDM_PAGES *table, BOOLEAN mapped_still);

#endif
