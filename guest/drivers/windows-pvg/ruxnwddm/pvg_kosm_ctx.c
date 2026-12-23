// SPDX-License-Identifier: GPL-2.0-only OR MIT
//
// Kosmodrom context, region (GUEST slab + SURFACE), user-mode mapping,
// and D3DKMTEscape dispatch for ruxnwddm.

#include "pvg_kosm.h"

#define POOL_TAG_CTX	'cxuR'
#define POOL_TAG_REG	'rxuR'

#define MAX_RING_BYTES		(4u << 20)
#define MIN_RING_BYTES		4096u
#define MAX_VALUES_COUNT	(1u << 20)
#define MAX_EVENTS_COUNT	(1u << 20)
#define MAX_COMPL_COUNT		(64u << 10)

NTKERNELAPI NTSTATUS NTAPI ZwProtectVirtualMemory(HANDLE ProcessHandle, PVOID *BaseAddress,
						  PSIZE_T RegionSize, ULONG NewProtect,
						  PULONG OldProtect);

static BOOLEAN is_pow2_u32(ULONG v)
{
	return v != 0 && (v & (v - 1u)) == 0;
}

static NTSTATUS map_nonpaged_user(PVOID va, SIZE_T bytes, MEMORY_CACHING_TYPE cache,
				  BOOLEAN read_only, PMDL *mdl_out, PVOID *user_out)
{
	PMDL mdl;
	PVOID user = NULL;

	*mdl_out = NULL;
	*user_out = NULL;
	mdl = IoAllocateMdl(va, (ULONG)bytes, FALSE, FALSE, NULL);
	if (!mdl)
		return STATUS_INSUFFICIENT_RESOURCES;
	MmBuildMdlForNonPagedPool(mdl);

	__try {
		user = MmMapLockedPagesSpecifyCache(mdl, UserMode, cache, NULL, FALSE,
						    NormalPagePriority | MdlMappingNoExecute);
	} __except (EXCEPTION_EXECUTE_HANDLER) {
		user = NULL;
	}
	if (!user) {
		IoFreeMdl(mdl);
		return STATUS_INSUFFICIENT_RESOURCES;
	}
	if (read_only) {
		PVOID base = user;
		SIZE_T sz = bytes;
		ULONG old_prot = 0;

		(void)ZwProtectVirtualMemory(ZwCurrentProcess(), &base, &sz, PAGE_READONLY,
					     &old_prot);
	}
	*mdl_out = mdl;
	*user_out = user;
	return STATUS_SUCCESS;
}

static NTSTATUS map_io_user(PHYSICAL_ADDRESS phys, SIZE_T bytes, PMDL *mdl_out, PVOID *user_out)
{
	PMDL mdl;
	PPFN_NUMBER pfns;
	SIZE_T count = bytes >> PAGE_SHIFT, i;
	PFN_NUMBER base_pfn = (PFN_NUMBER)(phys.QuadPart >> PAGE_SHIFT);
	PVOID user = NULL;

	*mdl_out = NULL;
	*user_out = NULL;
	mdl = IoAllocateMdl(NULL, (ULONG)bytes, FALSE, FALSE, NULL);
	if (!mdl)
		return STATUS_INSUFFICIENT_RESOURCES;
	mdl->MdlFlags |= MDL_PAGES_LOCKED | MDL_IO_SPACE;
	pfns = MmGetMdlPfnArray(mdl);
	for (i = 0; i < count; i++)
		pfns[i] = base_pfn + i;

	__try {
		user = MmMapLockedPagesSpecifyCache(mdl, UserMode, MmNonCached, NULL, FALSE,
						    NormalPagePriority | MdlMappingNoExecute);
	} __except (EXCEPTION_EXECUTE_HANDLER) {
		user = NULL;
	}
	if (!user) {
		IoFreeMdl(mdl);
		return STATUS_INSUFFICIENT_RESOURCES;
	}
	*mdl_out = mdl;
	*user_out = user;
	return STATUS_SUCCESS;
}

static void unmap_user(PMDL *mdl, PVOID *user, PEPROCESS owner)
{
	if (*mdl && *user && PsGetCurrentProcess() == owner) {
		MmUnmapLockedPages(*user, *mdl);
		IoFreeMdl(*mdl);
		*user = NULL;
		*mdl = NULL;
	}
}

// A context has one linear view in each of the kernel, process and helper.
// Only the GUEST wire form also needs one linear guest physical range.
static NTSTATUS ctx_alloc_block(RUXNWDDM_KOSM_CTX *ctx, ULONG total, ULONG minor,
				struct ruxnwddm_escape_kosm_open *req)
{
	NTSTATUS st = ruxnwddm_alloc_pages(&ctx->block, total);

	if (NT_SUCCESS(st)) {
		ctx->hdr = ctx->block.va;
		return STATUS_SUCCESS;
	}
	if (st == STATUS_INSUFFICIENT_RESOURCES && minor >= 5 && ctx->kosm->pages_enabled) {
		st = kosm_pages_alloc(total, MmCached, &ctx->block_pages,
				      &ctx->block_table, &ctx->block_pieces);
		if (NT_SUCCESS(st)) {
			ctx->hdr = MmGetSystemAddressForMdlSafe(ctx->block_pages,
							       NormalPagePriority | MdlMappingNoExecute);
			if (!ctx->hdr)
				return STATUS_INSUFFICIENT_RESOURCES;
			RtlZeroMemory(ctx->hdr, total);
			return STATUS_SUCCESS;
		}
	}
	// Only allocation failure, before mapping or publishing anything, may
	// request a smaller layout from winemetal.
	if (st == STATUS_INSUFFICIENT_RESOURCES)
		req->block_size = total;
	return st;
}

static void ctx_unmap_block(RUXNWDDM_KOSM_CTX *ctx)
{
	if (ctx->block_pages)
		kosm_pages_unmap_user(ctx->block_pages, &ctx->block_va, ctx->process);
	else
		unmap_user(&ctx->block_mdl, &ctx->block_va, ctx->process);
}

// The process mapping can be gone while the kernel still needs the header
// and the helper still owns the block. Drop those only at the last reference.
static void ctx_free_block(RUXNWDDM_KOSM_CTX *ctx)
{
	if (ctx->block_pages) {
		if (ctx->hdr)
			MmUnmapLockedPages(ctx->hdr, ctx->block_pages);
		kosm_pages_free(&ctx->block_pages, &ctx->block_table, ctx->block_va != NULL);
	} else {
		ruxnwddm_free_pages(&ctx->block);
	}
}

void kosm_ctx_hold(RUXNWDDM_KOSM_CTX *ctx)
{
	InterlockedIncrement(&ctx->refs);
}

void kosm_ctx_drop(RUXNWDDM_KOSM_CTX *ctx)
{
	RUXNWDDM_KOSM *kosm;

	if (InterlockedDecrement(&ctx->refs) > 0)
		return;
	kosm = ctx->kosm;
	ctx_free_block(ctx);
	ruxnwddm_lock(&kosm->lock);
	kosm->used[ctx->index / 32u] &= ~(1u << (ctx->index % 32u));
	ruxnwddm_unlock(&kosm->lock);
	if (ctx->process)
		ObDereferenceObject(ctx->process);
	ExFreePoolWithTag(ctx, POOL_TAG_CTX);
}

void kosm_region_hold(RUXNWDDM_KOSM_REGION *region)
{
	InterlockedIncrement(&region->refs);
}

void kosm_region_drop(RUXNWDDM_KOSM_REGION *region)
{
	RUXNWDDM_KOSM_CTX *ctx;
	RUXNWDDM_KOSM *kosm;

	if (InterlockedDecrement(&region->refs) > 0)
		return;
	ctx = region->ctx;
	kosm = ctx->kosm;
	if (region->kind == KOSM_REGION_SURFACE) {
		InterlockedDecrement(&region->surface->kosm_regions);
		pvg_surface_drop(kosm->adapter->pvg, region->surface);
	} else if (region->kind == KOSM_REGION_PAGES) {
		kosm_pages_free(&region->pages_mdl, &region->pieces_table,
				region->user_va != NULL);
		kosm_count_add(kosm, &kosm->counts.region_bytes, -(LONG64)region->size);
	} else {
		kosm_pool_free(kosm, region->slab_idx, region->slab_first_page,
			       region->slab_pages, &region->direct);
		kosm_count_add(kosm, &kosm->counts.region_bytes, -(LONG64)region->size);
	}
	ExFreePoolWithTag(region, POOL_TAG_REG);
	kosm_ctx_drop(ctx);
}

static NTSTATUS region_let_go_locked(RUXNWDDM_KOSM_CTX *ctx, RUXNWDDM_KOSM_REGION *region,
				     BOOLEAN close_sent)
{
	struct kosm_k_region_free rec;
	KIRQL irql;
	NTSTATUS st;

	RtlZeroMemory(&rec, sizeof(rec));
	rec.hdr = KOSM_HDR(KOSM_OP_K_REGION_FREE, KOSM_WORDS(rec), ctx->index);
	rec.region = region->id;
	rec.serial = region->serial;
	rec.free_seq = (ULONG)(ctx->frees + 1ULL);

	// After CTX_CLOSE no FREE is sent: "closed" releases the region.
	st = close_sent ? STATUS_DEVICE_REMOVED : kosm_kring_put(ctx->kosm, &rec, sizeof(rec));
	if (!NT_SUCCESS(st) && !ctx->closed && !kosm_helper_gone(ctx->kosm))
		return st;	// Still in ctx->regions, so the caller can retry.
	ctx->regions[region->id] = NULL;
	if (region->kind == KOSM_REGION_GUEST)
		unmap_user(&region->mdl, &region->user_va, ctx->process);
	else if (region->kind == KOSM_REGION_PAGES)
		kosm_pages_unmap_user(region->pages_mdl, &region->user_va, ctx->process);

	// If there was no room for FREE at close, only CTX_CLOSE or actual
	// helper loss can release the region. Reserve no unsent sequence.
	region->free_seq = NT_SUCCESS(st) ? ++ctx->frees : 0;
	KeAcquireSpinLock(&ctx->wait_lock, &irql);
	ctx->reaping++;
	kosm_ctx_wait_bits_locked(ctx);
	KeReleaseSpinLock(&ctx->wait_lock, irql);

	kosm_region_hold(region);
	kosm_reap_add_region(ctx->kosm, region);
	kosm_region_drop(region);
	return STATUS_SUCCESS;
}

static NTSTATUS ctx_open(RUXNWDDM_KOSM *kosm, RUXNWDDM_DEVICE *dev,
			 struct ruxnwddm_escape_kosm_open *req)
{
	RUXNWDDM_KOSM_CTX *ctx;
	struct kosm_k_ctx_open rec;
	ULONG queues, ring, values, events, compl, minor, off;
	ULONG compl_off, regions_off, events_off, values_off, ring_off, total, idx;
	NTSTATUS st;
	KIRQL irql;

	if (kosm_helper_gone(kosm))
		return STATUS_DEVICE_REMOVED;
	req->block_size = 0;
	if (req->flags)
		return STATUS_INVALID_PARAMETER;
	if ((req->version >> 16) != KOSM_VERSION_MAJOR)
		return STATUS_REVISION_MISMATCH;

	queues = req->queues ? req->queues : 1u;
	ring = req->ring_size ? req->ring_size : (64u << 10);
	values = req->values_count ? req->values_count : KOSM_VALUES_DEFAULT;
	events = req->events_count ? req->events_count : 4096u;
	compl = req->compl_count ? req->compl_count : 1024u;
	if (queues > KOSM_MAX_QUEUES || !is_pow2_u32(ring) || ring < MIN_RING_BYTES ||
	    ring > MAX_RING_BYTES || !values || values > MAX_VALUES_COUNT ||
	    events <= KOSM_GATES || events > MAX_EVENTS_COUNT ||
	    !is_pow2_u32(compl) || compl > MAX_COMPL_COUNT)
		return STATUS_INVALID_PARAMETER;

	minor = min(req->version & 0xffffu, kosm->helper_version & 0xffffu);
	minor = min(minor, KOSM_VERSION_MINOR);

	ctx = ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(*ctx), POOL_TAG_CTX);
	if (!ctx)
		return STATUS_INSUFFICIENT_RESOURCES;
	ctx->kosm = kosm;
	ruxnwddm_lock_init(&ctx->lock);
	KeInitializeSpinLock(&ctx->wait_lock);
	InitializeListHead(&ctx->waiter_list);
	InitializeListHead(&ctx->binds);
	InitializeListHead(&ctx->close_link);
	InitializeListHead(&ctx->reap_link);
	ctx->refs = 1;
	ctx->queues = queues;
	ctx->events_count = events;
	ctx->process = PsGetCurrentProcess();
	ObReferenceObject(ctx->process);

	off = sizeof(struct kosm_ctx_header);
	compl_off = (ULONG)KOSM_ALIGN_UP(off, KOSM_LINE);
	regions_off = (ULONG)KOSM_ALIGN_UP(compl_off + compl * sizeof(struct kosm_completion), KOSM_LINE);
	events_off = (ULONG)KOSM_ALIGN_UP(regions_off + KOSM_REGIONS * sizeof(struct kosm_region_slot), KOSM_LINE);
	values_off = (ULONG)KOSM_ALIGN_UP(events_off + events * 8u, KOSM_LINE);
	ring_off = (ULONG)KOSM_ALIGN_UP(values_off + values * sizeof(struct kosm_value_slot), KOSM_HOST_PAGE);
	total = (ULONG)KOSM_ALIGN_UP(ring_off + ring, KOSM_HOST_PAGE);

	st = ctx_alloc_block(ctx, total, minor, req);
	if (!NT_SUCCESS(st))
		goto err_free_block;
	ctx->block_size = total;
	ctx->events_offset = events_off;
	ctx->hdr->ring_offset = ring_off;
	ctx->hdr->ring_size = ring;
	ctx->hdr->compl_offset = compl_off;
	ctx->hdr->compl_count = compl;
	ctx->hdr->values_offset = values_off;
	ctx->hdr->values_count = values;
	ctx->hdr->events_offset = events_off;
	ctx->hdr->events_count = events;
	ctx->hdr->regions_offset = regions_off;
	ctx->hdr->regions_count = KOSM_REGIONS;
	ctx->hdr->block_size = total;
	ctx->hdr->queues = queues;

	ruxnwddm_lock(&kosm->lock);
	for (idx = 0; idx < KOSM_MAX_CONTEXTS; idx++) {
		if (!(kosm->used[idx / 32u] & (1u << (idx % 32u))))
			break;
	}
	if (idx >= KOSM_MAX_CONTEXTS || dev->kosm_ctx != NULL) {
		ruxnwddm_unlock(&kosm->lock);
		st = idx >= KOSM_MAX_CONTEXTS ? STATUS_TOO_MANY_OPENED_FILES : STATUS_DEVICE_BUSY;
		goto err_free_block;
	}
	kosm->used[idx / 32u] |= (1u << (idx % 32u));
	ctx->open_serial = ++kosm->open_serial ? kosm->open_serial : ++kosm->open_serial;
	ruxnwddm_unlock(&kosm->lock);

	ctx->index = idx;
	ctx->kctx = &kosm->kb->ctx[idx];
	ctx->hdr->ctx_index = idx;
	ctx->hdr->version = (KOSM_VERSION_MAJOR << 16) | minor;
	ctx->hdr->state = KOSM_STATE_OK;
	RtlZeroMemory((PVOID)ctx->kctx, sizeof(*ctx->kctx));
	*(volatile ULONG *)&kosm->kb->ctx_wait[idx] = 0;
	KeMemoryBarrier();
	*(volatile ULONG *)&ctx->hdr->magic = KOSM_MAGIC;

	if (ctx->block_pages)
		st = kosm_pages_map_user(ctx->block_pages, MmCached, &ctx->block_va);
	else
		st = map_nonpaged_user(ctx->block.va, total, MmCached, FALSE, &ctx->block_mdl, &ctx->block_va);
	if (NT_SUCCESS(st))
		st = map_nonpaged_user(kosm->dev_pages.va, KOSM_HOST_PAGE, MmCached, TRUE,
				       &ctx->dev_mdl, &ctx->dev_va);
	if (!NT_SUCCESS(st))
		goto err_unmap;
	// Best-effort doorbell user mapping; callers fall back to KOSM_DOORBELL if 0.
	(void)map_io_user(kosm->doorbell_phys, KOSM_BAR_PAGE, &ctx->db_mdl, &ctx->db_va);

	KeAcquireSpinLock(&kosm->ctx_lock, &irql);
	kosm->ctx[idx] = ctx;
	KeReleaseSpinLock(&kosm->ctx_lock, irql);

	RtlZeroMemory(&rec, sizeof(rec));
	rec.hdr = KOSM_HDR(KOSM_OP_K_CTX_OPEN, KOSM_WORDS(rec), idx);
	rec.version = ctx->hdr->version;
	if (ctx->block_pages) {
		rec.kind = KOSM_REGION_PAGES;
		rec.gpa = kosm_u64_make((ULONG64)ctx->block_table.phys.QuadPart);
		rec.pad = ctx->block_pieces;
	} else {
		rec.kind = KOSM_REGION_GUEST;
		rec.gpa = kosm_u64_make((ULONG64)ctx->block.phys.QuadPart);
	}
	rec.size = total;
	rec.pid = (ULONG)(ULONG_PTR)PsGetCurrentProcessId();
	rec.open_serial = ctx->open_serial;
	rec.queues = queues;
	rec.ring_offset = ring_off;
	rec.ring_size = ring;
	rec.compl_offset = compl_off;
	rec.compl_count = compl;
	rec.values_offset = values_off;
	rec.values_count = values;
	rec.events_offset = events_off;
	rec.events_count = events;
	rec.regions_offset = regions_off;
	rec.regions_count = KOSM_REGIONS;
	st = kosm_kring_put(kosm, &rec, sizeof(rec));
	if (!NT_SUCCESS(st)) {
		KeAcquireSpinLock(&kosm->ctx_lock, &irql);
		kosm->ctx[idx] = NULL;
		KeReleaseSpinLock(&kosm->ctx_lock, irql);
		unmap_user(&ctx->db_mdl, &ctx->db_va, ctx->process);
		unmap_user(&ctx->dev_mdl, &ctx->dev_va, ctx->process);
		ctx_unmap_block(ctx);
		// DPC or stop may have taken a reference before unregistering.
		kosm_ctx_drop(ctx);
		return st;
	}

	dev->kosm_ctx = ctx;
	req->version = ctx->hdr->version;
	req->queues = queues;
	req->ring_size = ring;
	req->values_count = values;
	req->events_count = events;
	req->compl_count = compl;
	req->regions_count = KOSM_REGIONS;
	req->ctx_index = idx;
	req->block_size = total;
	req->block_va = (ULONG64)(ULONG_PTR)ctx->block_va;
	req->device_va = (ULONG64)(ULONG_PTR)ctx->dev_va;
	req->device_size = KOSM_HOST_PAGE;
	req->doorbell_va = (ULONG64)(ULONG_PTR)ctx->db_va;
	return STATUS_SUCCESS;

err_unmap:
	unmap_user(&ctx->db_mdl, &ctx->db_va, ctx->process);
	unmap_user(&ctx->dev_mdl, &ctx->dev_va, ctx->process);
	ctx_unmap_block(ctx);
	ruxnwddm_lock(&kosm->lock);
	kosm->used[idx / 32u] &= ~(1u << (idx % 32u));
	ruxnwddm_unlock(&kosm->lock);
err_free_block:
	ctx_free_block(ctx);
	ObDereferenceObject(ctx->process);
	ExFreePoolWithTag(ctx, POOL_TAG_CTX);
	return st;
}

static NTSTATUS region_surface(RUXNWDDM_KOSM *kosm, RUXNWDDM_DEVICE *dev,
			       RUXNWDDM_KOSM_CTX *ctx, struct ruxnwddm_escape_kosm_region *req)
{
	RUXNWDDM_CLIENT *client = dev->client;
	struct pvg_surface *surface = NULL;
	RUXNWDDM_KOSM_REGION *region;
	struct kosm_k_region_new rec;
	ULONG id, mapping = 0;
	NTSTATUS st;

	if (req->size || (req->flags & ~KOSM_REGION_IMPORTED))
		return STATUS_INVALID_PARAMETER;
	if (req->flags & KOSM_REGION_IMPORTED) {
		st = pvg_surface_hold_token(kosm->adapter->pvg, req->surface_token, &surface);
	} else {
		if (!client)
			return STATUS_INVALID_PARAMETER;
		if (PsGetCurrentProcess() != client->process)
			return STATUS_ACCESS_DENIED;
		ruxnwddm_lock(&client->lock);
		if (req->surface_handle && req->surface_handle <= client->surface_count &&
		    client->surfaces[req->surface_handle - 1]) {
			surface = client->surfaces[req->surface_handle - 1];
			pvg_surface_hold(kosm->adapter->pvg, surface);
			st = STATUS_SUCCESS;
		} else {
			st = STATUS_INVALID_HANDLE;
		}
		ruxnwddm_unlock(&client->lock);
	}
	if (NT_SUCCESS(st))
		st = kosm_surface_mapping(kosm, surface,
					  req->surface_format ? req->surface_format : kosm_surface_format(surface),
					  TRUE, &mapping);
	if (!NT_SUCCESS(st)) {
		if (surface)
			pvg_surface_drop(kosm->adapter->pvg, surface);
		return st;
	}

	region = ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(*region), POOL_TAG_REG);
	if (!region) {
		InterlockedDecrement(&surface->kosm_regions);
		pvg_surface_drop(kosm->adapter->pvg, surface);
		return STATUS_INSUFFICIENT_RESOURCES;
	}
	InitializeListHead(&region->reap_link);
	region->refs = 1;
	region->kind = KOSM_REGION_SURFACE;
	region->flags = req->flags;
	region->size = surface->bytes;
	region->surface = surface;
	region->slab_idx = -1;

	ruxnwddm_lock(&ctx->lock);
	for (id = 1; id < KOSM_REGIONS && ctx->regions[id]; id++)
		;
	if (ctx->closed || kosm->stopping || id >= KOSM_REGIONS) {
		BOOLEAN closed = ctx->closed || kosm->stopping;

		ruxnwddm_unlock(&ctx->lock);
		if (!closed)
			kosm_count_add(kosm, &kosm->counts.region_fails, 1);
		InterlockedDecrement(&surface->kosm_regions);
		pvg_surface_drop(kosm->adapter->pvg, surface);
		ExFreePoolWithTag(region, POOL_TAG_REG);
		return closed ? STATUS_DEVICE_REMOVED : STATUS_INSUFFICIENT_RESOURCES;
	}
	ruxnwddm_lock(&kosm->lock);
	region->serial = ++kosm->region_serial ? kosm->region_serial : ++kosm->region_serial;
	ruxnwddm_unlock(&kosm->lock);
	region->id = id;
	region->ctx = ctx;
	kosm_ctx_hold(ctx);

	RtlZeroMemory(&rec, sizeof(rec));
	rec.hdr = KOSM_HDR(KOSM_OP_K_REGION_NEW, KOSM_WORDS(rec), ctx->index);
	rec.region = id;
	rec.serial = region->serial;
	rec.kind = KOSM_REGION_SURFACE;
	rec.flags = region->flags;
	rec.size = surface->bytes;
	rec.mapping_id = mapping;
	rec.width = surface->width;
	rec.height = surface->height;
	rec.pitch = surface->pitch;
	rec.format = kosm_surface_format(surface);
	st = kosm_kring_put(kosm, &rec, sizeof(rec));
	if (!NT_SUCCESS(st)) {
		ruxnwddm_unlock(&ctx->lock);
		kosm_region_drop(region);
		return st;
	}
	ctx->regions[id] = region;

	kosm_count_add(kosm, &kosm->counts.regions, 1);
	kosm_count_add(kosm, &kosm->counts.owned_regions, 1);
	if (rec.format == KOSM_SURFACE_FORMAT_F16)
		kosm_count_add(kosm, &kosm->counts.owned_fp16_regions, 1);
	req->region = id;
	req->serial = region->serial;
	req->size = surface->bytes;
	req->user_va = 0;
	req->width = surface->width;
	req->height = surface->height;
	req->pitch = surface->pitch;
	if (req->surface_token && (req->flags & KOSM_REGION_IMPORTED)) {
		RUXNWDDM_BLT_DESTS *t = &kosm->adapter->blt_dests;
		struct ruxnwddm_mapping_sample sample = {
			HandleToULong(PsGetCurrentProcessId()), ctx->index, mapping, (ULONG)req->surface_token,
			surface->width, surface->height
		};
		KIRQL irql;

		KeAcquireSpinLock(&t->lock, &irql);
		t->mappings[t->mapping_count++ % RUXNWDDM_MAPPING_SAMPLES] = sample;
		KeReleaseSpinLock(&t->lock, irql);
	}
	ruxnwddm_unlock(&ctx->lock);
	return STATUS_SUCCESS;
}

static NTSTATUS region_create(RUXNWDDM_KOSM *kosm, RUXNWDDM_DEVICE *dev,
			      RUXNWDDM_KOSM_CTX *ctx, struct ruxnwddm_escape_kosm_region *req)
{
	RUXNWDDM_KOSM_REGION *region;
	struct kosm_k_region_new rec;
	MEMORY_CACHING_TYPE cache;
	PVOID kva = NULL;
	ULONG id;
	NTSTATUS st;

	if (kosm_helper_gone(kosm))
		return STATUS_DEVICE_REMOVED;
	if (req->kind == KOSM_REGION_SURFACE)
		return region_surface(kosm, dev, ctx, req);
	if (req->kind != KOSM_REGION_GUEST || !req->size || (req->size % KOSM_HOST_PAGE) ||
	    req->size > KOSM_REGION_MOST ||
	    (req->flags & ~(KOSM_REGION_WRITE_COMBINED | KOSM_REGION_STREAMS)))
		return STATUS_INVALID_PARAMETER;

	region = ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(*region), POOL_TAG_REG);
	if (!region)
		return STATUS_INSUFFICIENT_RESOURCES;
	InitializeListHead(&region->reap_link);
	region->refs = 1;
	region->kind = kosm->pages_enabled ? KOSM_REGION_PAGES : KOSM_REGION_GUEST;
	region->flags = req->flags;
	region->size = req->size;
	region->slab_idx = -1;

	cache = (req->flags & KOSM_REGION_WRITE_COMBINED) ? MmWriteCombined : MmCached;
	if (region->kind == KOSM_REGION_PAGES) {
		st = kosm_pages_alloc(req->size, cache, &region->pages_mdl,
				      &region->pieces_table, &region->piece_count);
		if (!NT_SUCCESS(st)) {
			kosm_count_add(kosm, &kosm->counts.region_fails, 1);
			ExFreePoolWithTag(region, POOL_TAG_REG);
			return st;
		}
		st = kosm_pages_map_user(region->pages_mdl, cache, &region->user_va);
		if (!NT_SUCCESS(st)) {
			kosm_pages_free(&region->pages_mdl, &region->pieces_table, FALSE);
			ExFreePoolWithTag(region, POOL_TAG_REG);
			return st;
		}
	} else {
		st = kosm_pool_alloc(kosm, req->size, &region->slab_idx,
				     &region->slab_first_page, &region->slab_pages,
				     &region->direct, &kva, &region->phys);
		if (!NT_SUCCESS(st)) {
			kosm_count_add(kosm, &kosm->counts.region_fails, 1);
			ExFreePoolWithTag(region, POOL_TAG_REG);
			return st;
		}
		st = map_nonpaged_user(kva, (SIZE_T)req->size, cache, FALSE, &region->mdl,
				       &region->user_va);
		if (!NT_SUCCESS(st)) {
			kosm_pool_free(kosm, region->slab_idx, region->slab_first_page,
				       region->slab_pages, &region->direct);
			ExFreePoolWithTag(region, POOL_TAG_REG);
			return st;
		}
	}

	ruxnwddm_lock(&ctx->lock);
	for (id = 1; id < KOSM_REGIONS && ctx->regions[id]; id++)
		;
	if (ctx->closed || id >= KOSM_REGIONS) {
		BOOLEAN closed = ctx->closed;

		ruxnwddm_unlock(&ctx->lock);
		if (!closed)
			kosm_count_add(kosm, &kosm->counts.region_fails, 1);
		if (region->kind == KOSM_REGION_PAGES) {
			kosm_pages_unmap_user(region->pages_mdl, &region->user_va, ctx->process);
			kosm_pages_free(&region->pages_mdl, &region->pieces_table,
					region->user_va != NULL);
		} else {
			unmap_user(&region->mdl, &region->user_va, ctx->process);
			kosm_pool_free(kosm, region->slab_idx, region->slab_first_page,
				       region->slab_pages, &region->direct);
		}
		ExFreePoolWithTag(region, POOL_TAG_REG);
		return closed ? STATUS_DEVICE_REMOVED : STATUS_INSUFFICIENT_RESOURCES;
	}
	ruxnwddm_lock(&kosm->lock);
	region->serial = ++kosm->region_serial ? kosm->region_serial : ++kosm->region_serial;
	ruxnwddm_unlock(&kosm->lock);
	region->id = id;
	region->ctx = ctx;
	kosm_ctx_hold(ctx);

	RtlZeroMemory(&rec, sizeof(rec));
	rec.hdr = KOSM_HDR(KOSM_OP_K_REGION_NEW, KOSM_WORDS(rec), ctx->index);
	rec.region = id;
	rec.serial = region->serial;
	rec.kind = region->kind;
	rec.flags = region->flags;
	rec.size = (ULONG)region->size;
	if (region->kind == KOSM_REGION_PAGES) {
		rec.where = kosm_u64_make((ULONG64)region->pieces_table.phys.QuadPart);
		rec.mapping_id = region->piece_count;
	} else {
		rec.where = kosm_u64_make((ULONG64)region->phys.QuadPart);
	}
	st = kosm_kring_put(kosm, &rec, sizeof(rec));
	if (!NT_SUCCESS(st)) {
		ruxnwddm_unlock(&ctx->lock);
		if (region->kind == KOSM_REGION_PAGES)
			kosm_pages_unmap_user(region->pages_mdl, &region->user_va, ctx->process);
		else
			unmap_user(&region->mdl, &region->user_va, ctx->process);
		return st;
	}
	ctx->regions[id] = region;
	ruxnwddm_unlock(&ctx->lock);

	kosm_count_add(kosm, &kosm->counts.regions, 1);
	kosm_count_add(kosm, &kosm->counts.region_bytes, (LONG64)region->size);
	req->region = id;
	req->serial = region->serial;
	req->user_va = (ULONG64)(ULONG_PTR)region->user_va;
	return STATUS_SUCCESS;
}

static NTSTATUS region_free_escape(RUXNWDDM_KOSM_CTX *ctx,
				   const struct ruxnwddm_escape_kosm_region_free *req)
{
	RUXNWDDM_KOSM_REGION *region;
	NTSTATUS st;

	if (!req->region || req->region >= KOSM_REGIONS)
		return STATUS_INVALID_PARAMETER;
	ruxnwddm_lock(&ctx->lock);
	region = ctx->regions[req->region];
	if (!region || region->serial != req->serial) {
		ruxnwddm_unlock(&ctx->lock);
		return STATUS_NOT_FOUND;
	}
	st = region_let_go_locked(ctx, region, FALSE);
	ruxnwddm_unlock(&ctx->lock);
	return st;
}

// At D3/stop the old Kosm contexts will not survive. Release their owned
// regions while the helper can still acknowledge them, including resources
// whose WDDM allocation remains live across the power transition.
BOOLEAN kosm_quiesce_surface_regions(RUXNWDDM_KOSM *kosm)
{
	ULONG i, slot;
	KIRQL irql;

	for (i = 0; i < KOSM_MAX_CONTEXTS; i++) {
		RUXNWDDM_KOSM_CTX *ctx;

		KeAcquireSpinLock(&kosm->ctx_lock, &irql);
		ctx = kosm->ctx[i];
		if (ctx)
			kosm_ctx_hold(ctx);
		KeReleaseSpinLock(&kosm->ctx_lock, irql);
		if (!ctx)
			continue;
		ruxnwddm_lock(&ctx->lock);
		for (slot = 1; slot < KOSM_REGIONS; slot++) {
			RUXNWDDM_KOSM_REGION *region = ctx->regions[slot];

			if (region && region->kind == KOSM_REGION_SURFACE &&
			    !NT_SUCCESS(region_let_go_locked(ctx, region, FALSE))) {
				ruxnwddm_unlock(&ctx->lock);
				kosm_ctx_drop(ctx);
				return FALSE;
			}
		}
		ruxnwddm_unlock(&ctx->lock);
		kosm_ctx_drop(ctx);
	}
	return TRUE;
}

static void close_ctx(RUXNWDDM_KOSM_CTX *ctx)
{
	RUXNWDDM_KOSM *kosm = ctx->kosm;
	struct kosm_k_ctx_close rec;
	BOOLEAN close_sent;
	ULONG i;
	KIRQL irql;

	KeAcquireSpinLock(&kosm->ctx_lock, &irql);
	kosm->ctx[ctx->index] = NULL;
	KeReleaseSpinLock(&kosm->ctx_lock, irql);

	ruxnwddm_lock(&ctx->lock);
	ctx->closed = TRUE;
	kosm_ctx_wake(ctx, TRUE);
	*(volatile ULONG *)&ctx->hdr->state = KOSM_STATE_CLOSED;
	*(volatile ULONG *)&kosm->kb->ctx_wait[ctx->index] = KOSM_WAIT_CLOSE;

	RtlZeroMemory(&rec, sizeof(rec));
	rec.hdr = KOSM_HDR(KOSM_OP_K_CTX_CLOSE, KOSM_WORDS(rec), ctx->index);
	rec.open_serial = ctx->open_serial;
	close_sent = NT_SUCCESS(kosm_kring_put(kosm, &rec, sizeof(rec)));
	for (i = 1; i < KOSM_REGIONS; i++) {
		if (ctx->regions[i])
			region_let_go_locked(ctx, ctx->regions[i], close_sent);
	}
	ruxnwddm_unlock(&ctx->lock);

	unmap_user(&ctx->db_mdl, &ctx->db_va, ctx->process);
	unmap_user(&ctx->dev_mdl, &ctx->dev_va, ctx->process);
	ctx_unmap_block(ctx);

	kosm_ctx_hold(ctx);
	if (close_sent || kosm_helper_gone(kosm))
		kosm_reap_add_ctx(kosm, ctx);
	else
		kosm_reap_add_pending_close(kosm, ctx);
	kosm_ctx_drop(ctx);
}

void kosm_device_close(RUXNWDDM_DEVICE *dev)
{
	RUXNWDDM_KOSM_CTX *ctx;

	if (!dev)
		return;
	ruxnwddm_lock(&dev->kosm_ctx_lock);
	ctx = dev->kosm_ctx;
	dev->kosm_ctx = NULL;
	ruxnwddm_unlock(&dev->kosm_ctx_lock);
	if (ctx)
		close_ctx(ctx);
}

static void fill_info(RUXNWDDM_ADAPTER *a, struct ruxnwddm_escape_kosm_info *info, UINT size)
{
	RUXNWDDM_KOSM *kosm = a->kosm;
	ULONG open = 0, i;
	KIRQL irql;

	RtlZeroMemory((PUCHAR)info + sizeof(info->header), min(size, sizeof(*info)) - sizeof(info->header));
	info->bar4_length = a->kosm_length;
	info->interrupt_messages = a->interrupt_messages;
	info->kosm_only = 1;
	if (!kosm)
		return;
	info->ready = 1;
	info->helper_gone = kosm_helper_gone(kosm) ? 1u : 0u;
	info->helper_version = kosm->helper_version;
	info->helper_epoch = kosm->helper_epoch;
	info->pool_bytes = kosm->pool_bytes;
	info->pool_used_bytes = kosm->pool_used_bytes;
	ruxnwddm_lock(&kosm->lock);
	for (i = 0; i < KOSM_MAX_CONTEXTS; i++) {
		if (kosm->used[i / 32u] & (1u << (i % 32u)))
			open++;
	}
	ruxnwddm_unlock(&kosm->lock);
	info->contexts_open = open;
	info->kring_head = kosm->kring_head;
	info->kring_tail = kosm->kb ? *(volatile ULONG64 *)&kosm->kb->kring_tail : 0;

	KeAcquireSpinLock(&kosm->counts_lock, &irql);
	info->irqs = kosm->counts.irqs;
	info->woken = kosm->counts.woken;
	info->waits = kosm->counts.waits;
	info->slept = kosm->counts.slept;
	info->timeouts = kosm->counts.timeouts;
	info->doorbells = kosm->counts.doorbells;
	info->regions = kosm->counts.regions;
	info->region_bytes = kosm->counts.region_bytes;
	info->region_fails = kosm->counts.region_fails;
	info->kring_records = kosm->counts.kring_records;
	info->kring_room_waits = kosm->counts.kring_room_waits;
	info->event_binds = kosm->counts.event_binds;
	info->event_signalled = kosm->counts.event_signalled;
	if (size >= FIELD_OFFSET(struct ruxnwddm_escape_kosm_info, owned_fp16_regions)) {
		info->owned_shows = kosm->counts.owned_shows;
		info->shown = kosm->kb->shown_seq;
		info->show_refused = kosm->kb->show_refused;
		info->owned_regions = kosm->counts.owned_regions;
	}
	if (size >= sizeof(*info)) {
		info->owned_fp16_regions = kosm->counts.owned_fp16_regions;
		info->owned_fp16_shows = kosm->counts.owned_fp16_shows;
		info->standard_fp16_shows = kosm->counts.standard_fp16_shows;
		info->fp16_scanout = kosm_fp16_scanout(a);
	}
	KeReleaseSpinLock(&kosm->counts_lock, irql);
	if (size >= FIELD_OFFSET(struct ruxnwddm_escape_kosm_info, owned_fp16_regions) && a->pvg) {
		ruxnwddm_lock(&a->pvg->surfaces_lock);
		info->surfaces_enabled = kosm->surfaces_enabled;
		info->surfaces_made = kosm->surfaces_made;
		info->surfaces_waiting = kosm->dying_count;
		info->surface_frees_sent = kosm->surface_frees;
		info->surface_frees_acked = kosm->surface_acks;
		ruxnwddm_unlock(&a->pvg->surfaces_lock);
	}
}

static NTSTATUS ctx_escape(RUXNWDDM_KOSM *kosm, RUXNWDDM_DEVICE *dev, RUXNWDDM_KOSM_CTX *ctx,
			   void *data, UINT size)
{
	struct ruxnwddm_escape_header *hdr = data;

	switch (hdr->command) {
	case RUXNWDDM_ESCAPE_KOSM_REGION:
		if (size < sizeof(struct ruxnwddm_escape_kosm_region))
			return STATUS_BUFFER_TOO_SMALL;
		return region_create(kosm, dev, ctx, data);
	case RUXNWDDM_ESCAPE_KOSM_REGION_FREE:
		if (size < sizeof(struct ruxnwddm_escape_kosm_region_free))
			return STATUS_BUFFER_TOO_SMALL;
		return region_free_escape(ctx, data);
	case RUXNWDDM_ESCAPE_KOSM_WAIT:
		if (size < sizeof(struct ruxnwddm_escape_kosm_wait))
			return STATUS_BUFFER_TOO_SMALL;
		return kosm_wait_escape(ctx, data);
	case RUXNWDDM_ESCAPE_KOSM_EVENT_BIND:
		if (size < sizeof(struct ruxnwddm_escape_kosm_event_bind))
			return STATUS_BUFFER_TOO_SMALL;
		return kosm_event_bind_escape(ctx, data);
	case RUXNWDDM_ESCAPE_KOSM_DOORBELL:
		kosm_ring_doorbell(kosm);
		return STATUS_SUCCESS;
	default:
		return STATUS_INVALID_PARAMETER;
	}
}

NTSTATUS kosm_escape(RUXNWDDM_ADAPTER *a, RUXNWDDM_DEVICE *dev, void *data, UINT size)
{
	struct ruxnwddm_escape_header *hdr = data;
	RUXNWDDM_KOSM *kosm = a->kosm;
	RUXNWDDM_KOSM_CTX *ctx;
	NTSTATUS st;

	if (hdr->command == RUXNWDDM_ESCAPE_KOSM_INFO) {
		if (size < FIELD_OFFSET(struct ruxnwddm_escape_kosm_info, surfaces_enabled))
			return STATUS_BUFFER_TOO_SMALL;
		fill_info(a, data, size);
		return STATUS_SUCCESS;
	}
	if ((!kosm || kosm->stopping) && hdr->command != RUXNWDDM_ESCAPE_KOSM_CLOSE)
		return STATUS_DEVICE_DOES_NOT_EXIST;
	if (!dev)
		return STATUS_INVALID_DEVICE_REQUEST;
	ruxnwddm_lock(&dev->kosm_ctx_lock);
	if (hdr->command == RUXNWDDM_ESCAPE_KOSM_OPEN) {
		st = size < sizeof(struct ruxnwddm_escape_kosm_open) ? STATUS_BUFFER_TOO_SMALL :
			ctx_open(kosm, dev, data);
		ruxnwddm_unlock(&dev->kosm_ctx_lock);
		return st;
	}
	ctx = dev->kosm_ctx;
	if (!ctx || !ctx->kosm || (ctx->kosm != kosm && hdr->command != RUXNWDDM_ESCAPE_KOSM_CLOSE))
		st = STATUS_INVALID_HANDLE;
	else if (PsGetCurrentProcess() != ctx->process)
		st = STATUS_ACCESS_DENIED;
	else
		st = STATUS_SUCCESS;
	if (!NT_SUCCESS(st)) {
		ruxnwddm_unlock(&dev->kosm_ctx_lock);
		return st;
	}
	if (hdr->command == RUXNWDDM_ESCAPE_KOSM_CLOSE) {
		dev->kosm_ctx = NULL;
		ruxnwddm_unlock(&dev->kosm_ctx_lock);
		close_ctx(ctx);
		return STATUS_SUCCESS;
	}

	// Waits may sleep until another escape closes this very context.
	// Pin the kernel block across the operation without holding the device lock.
	kosm_ctx_hold(ctx);
	ruxnwddm_unlock(&dev->kosm_ctx_lock);
	st = ctx_escape(kosm, dev, ctx, data, size);
	kosm_ctx_drop(ctx);
	return st;
}
