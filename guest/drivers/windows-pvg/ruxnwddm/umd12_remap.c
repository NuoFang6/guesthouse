// SPDX-License-Identifier: MIT
// Optional UpdateTileMappings emulation for full, exclusive identity
// mappings. The texture stays committed. Save detached tiles in private
// slots, clear the texture and restore on same-heap reattachment.
// Writes while detached are not masked. No aliases, packed mips or
// residency savings. This path is for workloads that read NULL tiles.
#include "umd12.h"
#include "umd12_tile_plan.h"

#define TILE_BYTES D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES
#define SIDE 128u

struct tile_mapping {
	ID3D12Heap *heap;
	ID3D12Resource *saved;
	UINT slots[UMD12_TILE_SLOTS];
	BOOL disabled;
};

struct tile_commands {
	ID3D12Resource *zero;
	ID3D12CommandAllocator *alloc;
	ID3D12GraphicsCommandList *list;
	UINT64 last;
	UINT submissions;
	BOOL failed;
};

void umd12_tiles_init(UMD12_RESOURCE *r)
{
	char mode[2];
	const D3D12_RESOURCE_DESC *d = &r->desc;

	if (d->Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || d->MipLevels != 1 ||
	    d->DepthOrArraySize != 1 || d->SampleDesc.Count != 1 ||
	    d->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL) ||
	    (d->Format != DXGI_FORMAT_R8G8B8A8_UNORM && d->Format != DXGI_FORMAT_B8G8R8A8_UNORM) ||
	    !d->Width || !d->Height || d->Width > 16384 || d->Height > 16384 ||
	    d->Width % SIDE || d->Height % SIDE)
		return;
	if (GetEnvironmentVariableA("RUXNUMD_TILE_REMAP", mode, sizeof(mode)) == 1 && mode[0] == '1')
		r->tiles = umd_alloc(sizeof(*r->tiles));
}

void umd12_tiles_free(UMD12_RESOURCE *r)
{
	if (r->tiles->heap)
		ID3D12Heap_Release(r->tiles->heap);
	if (r->tiles->saved)
		ID3D12Resource_Release(r->tiles->saved);
	umd_free(r->tiles);
	r->tiles = NULL;
}

void umd12_tiles_queue_free(UMD12_COMMAND_QUEUE *q)
{
	struct tile_commands *c = q->tiles;

	if (c->list)
		ID3D12GraphicsCommandList_Release(c->list);
	if (c->alloc)
		ID3D12CommandAllocator_Release(c->alloc);
	if (c->zero)
		ID3D12Resource_Release(c->zero);
	umd_free(c);
	q->tiles = NULL;
}

// One allocator and zero page per queue. Lists can reset immediately,
// allocators only after their last submission has completed.
static BOOL begin_tiles(UMD12_COMMAND_QUEUE *q, UINT64 done)
{
	struct tile_commands *c = q->tiles;
	ID3D12Device *dev = q->dev->inner;
	D3D12_HEAP_PROPERTIES hp = { D3D12_HEAP_TYPE_UPLOAD, 0, 0, 1, 1 };
	D3D12_RESOURCE_DESC rd = { 0 };
	void *map;

	if (c) {
		if (c->failed)
			return FALSE;
		// Avoid accumulating recordings forever under continuous load.
		if (done >= c->last || c->submissions >= 32) {
			if (!umd12_async_wait(q, c->last, q->internal_event) ||
			    FAILED(ID3D12CommandAllocator_Reset(c->alloc)))
				return FALSE;
			c->submissions = 0;
		}
		return SUCCEEDED(ID3D12GraphicsCommandList_Reset(c->list, c->alloc, NULL));
	}
	q->tiles = c = umd_alloc(sizeof(*c));
	if (!c)
		return FALSE;
	rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
	rd.Width = TILE_BYTES;
	rd.Height = rd.DepthOrArraySize = rd.MipLevels = rd.SampleDesc.Count = 1;
	rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
	if (FAILED(ID3D12Device_CreateCommittedResource(dev, &hp, D3D12_HEAP_FLAG_NONE, &rd,
			D3D12_RESOURCE_STATE_GENERIC_READ, NULL, &IID_ID3D12Resource, (void **)&c->zero)) ||
	    FAILED(ID3D12Resource_Map(c->zero, 0, NULL, &map)))
		goto fail;
	umd_zero(map, TILE_BYTES);
	ID3D12Resource_Unmap(c->zero, 0, NULL);
	if (FAILED(ID3D12Device_CreateCommandAllocator(dev, q->type, &IID_ID3D12CommandAllocator, (void **)&c->alloc)) ||
	    FAILED(ID3D12Device_CreateCommandList(dev, 0, q->type, c->alloc, NULL,
						  &IID_ID3D12GraphicsCommandList, (void **)&c->list)))
		goto fail;
	return TRUE;
fail:
	umd12_tiles_queue_free(q);
	return FALSE;
}

// Do not use the application heap as scratch. It may have other placements.
static BOOL make_storage(UMD12_COMMAND_QUEUE *q, UMD12_RESOURCE *r)
{
	D3D12_HEAP_PROPERTIES hp = { D3D12_HEAP_TYPE_DEFAULT, 0, 0, 1, 1 };
	D3D12_RESOURCE_DESC rd = { 0 };
	UINT count = (UINT)r->desc.Width / SIDE * (r->desc.Height / SIDE);

	rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
	rd.Width = min(count, UMD12_TILE_SLOTS) * TILE_BYTES;
	rd.Height = rd.DepthOrArraySize = rd.MipLevels = rd.SampleDesc.Count = 1;
	rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
	return SUCCEEDED(ID3D12Device_CreateCommittedResource(q->dev->inner, &hp, D3D12_HEAP_FLAG_NONE, &rd,
			D3D12_RESOURCE_STATE_COMMON, NULL, &IID_ID3D12Resource, (void **)&r->tiles->saved));
}

enum tile_op { TILE_SAVE, TILE_CLEAR, TILE_RESTORE };

static void tile_copy(struct tile_commands *c, UMD12_RESOURCE *r, UINT index, UINT slot, enum tile_op op)
{
	UINT cols = (UINT)r->desc.Width / SIDE;
	UINT x = index % cols * SIDE, y = index / cols * SIDE;
	D3D12_BOX box = { x, y, 0, x + SIDE, y + SIDE, 1 };
	D3D12_TEXTURE_COPY_LOCATION image = { 0 }, linear = { 0 };

	image.pResource = r->inner;
	image.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
	linear.pResource = op == TILE_CLEAR ? c->zero : r->tiles->saved;
	linear.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
	linear.PlacedFootprint.Offset = (UINT64)slot * TILE_BYTES;
	linear.PlacedFootprint.Footprint = (D3D12_SUBRESOURCE_FOOTPRINT){ r->desc.Format, SIDE, SIDE, 1, SIDE * 4 };
	if (op == TILE_SAVE)
		ID3D12GraphicsCommandList_CopyTextureRegion(c->list, &linear, 0, 0, 0, &image, &box);
	else
		ID3D12GraphicsCommandList_CopyTextureRegion(c->list, &image, x, y, 0, &linear, NULL);
}

static void transition(ID3D12GraphicsCommandList *list, ID3D12Resource *r,
		       D3D12_RESOURCE_STATES before, D3D12_RESOURCE_STATES after)
{
	D3D12_RESOURCE_BARRIER b = { 0 };

	b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
	b.Transition.pResource = r;
	b.Transition.StateBefore = before;
	b.Transition.StateAfter = after;
	ID3D12GraphicsCommandList_ResourceBarrier(list, 1, &b);
}

static BOOL execute_tiles(UMD12_COMMAND_QUEUE *q, UMD12_RESOURCE *r, const struct tile_plan *p)
{
	struct tile_mapping *m = r->tiles;
	struct tile_commands *c;
	ID3D12CommandList *list;
	UINT64 done = ID3D12Fence_GetCompletedValue(q->internal_fence);
	UINT j;

	if (done == ~0ull || umd12_inner_work_lost(q->dev))
		return FALSE;
	if ((!m->saved && !make_storage(q, r)) || !begin_tiles(q, done))
		return FALSE;
	c = q->tiles;
	if (p->saved) {
		transition(c->list, r->inner, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE);
		for (j = 0; j < UMD12_TILE_SLOTS; j++)
			if (!m->slots[j] && p->slots[j])
				tile_copy(c, r, p->slots[j] - 1, j, TILE_SAVE);
	}
	transition(c->list, r->inner, p->saved ? D3D12_RESOURCE_STATE_COPY_SOURCE : D3D12_RESOURCE_STATE_COMMON,
		   D3D12_RESOURCE_STATE_COPY_DEST);
	for (j = 0; j < p->cleared; j++)
		tile_copy(c, r, p->first + j, 0, TILE_CLEAR);
	for (j = 0; j < UMD12_TILE_SLOTS; j++)
		if (m->slots[j] && !p->slots[j])
			tile_copy(c, r, m->slots[j] - 1, j, TILE_RESTORE);
	transition(c->list, r->inner, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON);
	if (FAILED(ID3D12GraphicsCommandList_Close(c->list))) {
		c->failed = TRUE;
		return FALSE;
	}
	list = (ID3D12CommandList *)c->list;
	ID3D12CommandQueue_ExecuteCommandLists(q->inner, 1, &list);
	c->submissions++;
	c->last = umd12_async_mark(q);
	if (!c->last) {
		UINT64 before = q->internal_value;

		umd12_queue_drain(q);
		c->last = q->internal_value;
		if (c->last == before || ID3D12Fence_GetCompletedValue(q->internal_fence) < c->last) {
			c->failed = TRUE;
			return FALSE;
		}
	}
	if (ID3D12Fence_GetCompletedValue(q->internal_fence) == ~0ull || umd12_inner_work_lost(q->dev)) {
		c->failed = TRUE;
		return FALSE;
	}
	return TRUE;
}

// Return to the ordinary committed image on a mapping we cannot represent.
// Never overwrite a saved slot by attempting a failed detach a second time.
static void disable_tiles(UMD12_COMMAND_QUEUE *q, UMD12_RESOURCE *r, BOOL recover)
{
	struct tile_mapping *m = r->tiles;
	struct tile_plan p = { 0 };
	UINT i;

	if (m->disabled)
		return;
	m->disabled = TRUE;
	for (i = 0; i < UMD12_TILE_SLOTS; i++)
		p.restored += !!m->slots[i];
	if (p.restored && (!recover || q->type != D3D12_COMMAND_LIST_TYPE_DIRECT || !execute_tiles(q, r, &p)))
		umd_logf("umd12 FAIL tile remap recovery pending %u", (ULONG64)p.restored);
}

BOOL umd12_tiles_update(UMD12_COMMAND_QUEUE *q, UMD12_RESOURCE *r, UINT regions,
			 const D3D12DDI_TILED_RESOURCE_COORDINATE *starts, const D3D12DDI_TILE_REGION_SIZE *sizes,
			 UMD12_HEAP *heap, UINT ranges, const D3D12DDI_TILE_RANGE_FLAGS *modes,
			 const UINT *offsets, const UINT *counts, D3D12DDI_TILE_MAPPING_FLAGS flags)
{
	struct tile_mapping *m = r->tiles;
	struct tile_plan p;
	D3D12DDI_TILE_RANGE_FLAGS mode = modes && ranges ? modes[0] : D3D12DDI_TILE_RANGE_FLAG_NONE;
	UINT cols = (UINT)r->desc.Width / SIDE, rows = r->desc.Height / SIDE;
	BOOL ok = FALSE, recover = TRUE;

	umd12_lock(q->dev);
	if (m->disabled)
		goto out;
	if (ranges == 1 && mode == D3D12DDI_TILE_RANGE_FLAG_SKIP) {
		ok = TRUE;
		goto out;
	}
	if (q->type != D3D12_COMMAND_LIST_TYPE_DIRECT || regions != 1 || ranges != 1 ||
	    flags & ~D3D12DDI_TILE_MAPPING_FLAG_NO_HAZARD ||
	    !plan_tiles(&p, m->slots, cols, rows, !m->heap, starts, sizes, mode,
			mode == D3D12DDI_TILE_RANGE_FLAG_NONE && offsets ? offsets[0] : 0, counts))
		goto out;
	if (mode == D3D12DDI_TILE_RANGE_FLAG_NONE) {
		if (!heap || heap->magic != UMD12_HEAP_MAGIC || !heap->inner ||
		    heap->desc.SizeInBytes < (UINT64)cols * rows * TILE_BYTES ||
		    (m->heap && m->heap != heap->inner))
			goto out;
		if (!m->heap) {
			m->heap = heap->inner;
			ID3D12Heap_AddRef(m->heap);
		}
	}
	if ((p.cleared || p.restored) && !execute_tiles(q, r, &p)) {
		umd_logf("umd12 FAIL tile remap submission first %u tiles %u", (ULONG64)p.first, (ULONG64)p.count);
		recover = FALSE;
		goto out;
	}
	umd_copy(m->slots, p.slots, sizeof(m->slots));
	umd_logf("umd12 UpdateTileMappings emulated first %u tiles %u saved %u cleared %u restored %u",
		 (ULONG64)p.first, (ULONG64)p.count, (ULONG64)p.saved, (ULONG64)p.cleared, (ULONG64)p.restored);
	ok = TRUE;
out:
	if (!ok && !m->disabled) {
		disable_tiles(q, r, recover);
		umd_logf("umd12 tile remap disabled mode %u regions %u ranges %u heap %u",
			 (ULONG64)mode, (ULONG64)regions, (ULONG64)ranges, (ULONG64)(heap != NULL));
	}
	umd12_unlock(q->dev);
	return ok;
}

void umd12_tiles_invalidate(UMD12_COMMAND_QUEUE *q, UMD12_RESOURCE *r)
{
	if (q && r && r->tiles) {
		umd12_lock(q->dev);
		disable_tiles(q, r, TRUE);
		umd12_unlock(q->dev);
	}
}
