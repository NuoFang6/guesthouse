// SPDX-License-Identifier: MIT
//
// What is presented, under RUXNUMD_FRAME_STATS=1 only (diagnostic): every
// 60th present, a line naming the presented resource (its size and
// format), and five texels of it (the centre and the centres of the four
// quarters) copied on the GPU into a small readback buffer and read on the
// CPU (a read of 40 bytes every 60 frames).
//
// The copies go on a command list of the driver's own, run on the present's
// queue at the present and waited for. Until 0.3.145 they were recorded
// into the present's command list, and in the Wukong benchmark that list
// adds no GPU work (its presents have no destination resource: "cl Present
// src/dst/added" ends in 0, r144), so whether the runtime ran it at all is
// not known: its zero texels did not prove the picture black.
//
// The frame trace's readback (umd12_trace_read.c) uses the same own list.

#include "umd12.h"

#define PROBE_EVERY	60
#define PROBE_TEXELS	5
#define PROBE_SLOT	512	// D3D12's placement alignment for footprints

static LONG presents;
static ID3D12Resource *readback;
static ID3D12GraphicsCommandList *own_list;
static UMD12_DEVICE *own_dev;
// One allocator, run and waited for, unless RUXNUMD_ASYNC_SUBMIT=1: then
// the present conversion runs without a wait (umd12_own_list_run_marked),
// and each slot's allocator is reset only once what it last ran is done.
static ID3D12CommandAllocator *own_alloc[UMD12_OWN_SLOTS];
static UMD12_COMMAND_QUEUE *own_queue[UMD12_OWN_SLOTS];
static UINT64 own_value[UMD12_OWN_SLOTS];
static UINT own_slot;
static HANDLE own_event;

static void own_release(void)
{
	UINT i;

	if (own_list)
		ID3D12GraphicsCommandList_Release(own_list);
	own_list = NULL;
	for (i = 0; i < UMD12_OWN_SLOTS; i++) {
		if (own_alloc[i])
			ID3D12CommandAllocator_Release(own_alloc[i]);
		own_alloc[i] = NULL;
		own_queue[i] = NULL;
		own_value[i] = 0;
	}
	own_slot = 0;
}

// The next slot's allocator, free: what it last ran is done.
static ID3D12CommandAllocator *own_next(UMD12_DEVICE *dev)
{
	UINT s;

	if (!umd12_async_on)
		return own_alloc[0];
	s = own_slot = (own_slot + 1) % UMD12_OWN_SLOTS;
	if (!own_alloc[s] && FAILED(ID3D12Device_CreateCommandAllocator(dev->inner, D3D12_COMMAND_LIST_TYPE_DIRECT,
									   &IID_ID3D12CommandAllocator,
									   (void **)&own_alloc[s])))
		own_alloc[s] = NULL;
	if (own_queue[s]) {
		if (!own_event)
			own_event = CreateEventW(NULL, FALSE, FALSE, NULL);
		if (!umd12_async_wait(own_queue[s], own_value[s], own_event))
			return NULL;
		own_queue[s] = NULL;
	}
	return own_alloc[s];
}

// The driver's own direct list, reset and open; NULL when it cannot be had.
// Only from the present (one thread at a time).
ID3D12GraphicsCommandList *umd12_own_list_begin(UMD12_DEVICE *dev)
{
	ID3D12CommandAllocator *alloc;

	if (!dev || !dev->inner)
		return NULL;
	if (own_dev != dev) {
		own_release();
		own_dev = dev;
		if (FAILED(ID3D12Device_CreateCommandAllocator(dev->inner, D3D12_COMMAND_LIST_TYPE_DIRECT,
							      &IID_ID3D12CommandAllocator, (void **)&own_alloc[0])))
			return NULL;
		if (FAILED(ID3D12Device_CreateCommandList(dev->inner, 0, D3D12_COMMAND_LIST_TYPE_DIRECT, own_alloc[0], NULL,
							  &IID_ID3D12GraphicsCommandList, (void **)&own_list))) {
			own_list = NULL;
			return NULL;
		}
		return own_list;
	}
	alloc = own_next(dev);
	if (!own_list || !alloc || FAILED(ID3D12CommandAllocator_Reset(alloc)) ||
	    FAILED(ID3D12GraphicsCommandList_Reset(own_list, alloc, NULL)))
		return NULL;
	return own_list;
}

// The slot the open own list records into (0 unless RUXNUMD_ASYNC_SUBMIT=1):
// what the list reads from slot-indexed memory stays until it is done.
UINT umd12_own_list_slot(void)
{
	return own_slot;
}

// Closes the own list, runs it on the queue and waits for it.
BOOL umd12_own_list_run(UMD12_COMMAND_QUEUE *q)
{
	ID3D12CommandList *lists[1];

	if (!own_list || FAILED(ID3D12GraphicsCommandList_Close(own_list)))
		return FALSE;
	if (!q || !q->inner)
		return FALSE;
	lists[0] = (ID3D12CommandList *)own_list;
	ID3D12CommandQueue_ExecuteCommandLists(q->inner, 1, lists);
	umd12_queue_drain(q);
	return TRUE;
}

// As umd12_own_list_run, but when the queue marks its submits
// (umd12_async.c) not waited for: the present after it waits on the GPU.
BOOL umd12_own_list_run_marked(UMD12_COMMAND_QUEUE *q)
{
	ID3D12CommandList *lists[1];
	UINT64 v;

	if (!q || !q->async || !umd12_async_on)
		return umd12_own_list_run(q);
	if (!own_list || FAILED(ID3D12GraphicsCommandList_Close(own_list)) || !q->inner)
		return FALSE;
	lists[0] = (ID3D12CommandList *)own_list;
	ID3D12CommandQueue_ExecuteCommandLists(q->inner, 1, lists);
	v = umd12_async_mark(q);
	if (!v) {
		umd12_queue_drain(q);
		return TRUE;
	}
	own_queue[own_slot] = q;
	own_value[own_slot] = v;
	return TRUE;
}

// A queue going: its slots are done (it was drained) and not waited on.
void umd12_own_list_forget_queue(UMD12_COMMAND_QUEUE *q)
{
	UINT i;

	for (i = 0; i < UMD12_OWN_SLOTS; i++)
		if (own_queue[i] == q)
			own_queue[i] = NULL;
}

static BOOL make_readback(UMD12_DEVICE *dev)
{
	D3D12_HEAP_PROPERTIES hp = { D3D12_HEAP_TYPE_READBACK, 0, 0, 1, 1 };
	D3D12_RESOURCE_DESC rd;

	if (readback)
		return TRUE;
	umd_zero(&rd, sizeof(rd));
	rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
	rd.Width = PROBE_TEXELS * PROBE_SLOT;
	rd.Height = 1;
	rd.DepthOrArraySize = 1;
	rd.MipLevels = 1;
	rd.SampleDesc.Count = 1;
	rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
	return SUCCEEDED(ID3D12Device_CreateCommittedResource(dev->inner, &hp, D3D12_HEAP_FLAG_NONE, &rd,
							      D3D12_RESOURCE_STATE_COPY_DEST, NULL,
							      &IID_ID3D12Resource, (void **)&readback));
}

// The bytes the five texels read as.
static void log_texels(UINT texel_bytes, DXGI_FORMAT format)
{
	static const char hex[] = "0123456789abcdef";
	char line[PROBE_TEXELS * 20];
	UINT i, k, n = 0;
	BYTE *p;

	if (FAILED(ID3D12Resource_Map(readback, 0, NULL, (void **)&p)))
		return;
	for (i = 0; i < PROBE_TEXELS; i++) {
		for (k = 0; k < texel_bytes && k < 8; k++) {
			line[n++] = hex[p[i * PROBE_SLOT + k] >> 4];
			line[n++] = hex[p[i * PROBE_SLOT + k] & 15];
		}
		line[n++] = ' ';
	}
	line[n] = 0;
	ID3D12Resource_Unmap(readback, 0, NULL);
	umd_logf("umd12 present probe: format %u, centre and quarter centres: %s", (ULONG64)format, UMD_S(line));
}

void umd12_probe_present(UMD12_COMMAND_LIST *cl, UMD12_COMMAND_QUEUE *q, UMD12_RESOURCE *src)
{
	static const UINT at[PROBE_TEXELS][2] = { { 2, 2 }, { 1, 1 }, { 3, 1 }, { 1, 3 }, { 3, 3 } };
	ID3D12GraphicsCommandList *l;
	UINT i, block = 1, texel_bytes;
	LONG frame;

	if (!umd12_stats_on || umd12_profile_on)
		return;
	frame = InterlockedIncrement(&presents);
	if (frame % PROBE_EVERY != 1 || !src || !src->inner || !cl || !cl->dev)
		return;
	umd_logf("umd12 present %u: source %X (inner %X), %u x %u, format %u, %u samples", (ULONG64)frame,
		 (ULONG64)(ULONG_PTR)src, (ULONG64)(ULONG_PTR)src->inner, src->desc.Width, (ULONG64)src->desc.Height,
		 (ULONG64)src->desc.Format, (ULONG64)src->desc.SampleDesc.Count);
	texel_bytes = umd12_element_bytes(src->desc.Format, &block);
	if (src->desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || src->desc.SampleDesc.Count > 1 ||
	    block > 1 || !texel_bytes || !make_readback(cl->dev))
		return;
	l = umd12_own_list_begin(cl->dev);
	if (!l) {
		umd_logf("umd12 present probe: no command list of the driver's own");
		return;
	}
	for (i = 0; i < PROBE_TEXELS; i++) {
		D3D12_TEXTURE_COPY_LOCATION dst, from;
		D3D12_BOX box;
		UINT x = (UINT)src->desc.Width * at[i][0] / 4, y = src->desc.Height * at[i][1] / 4;

		umd_zero(&dst, sizeof(dst));
		umd_zero(&from, sizeof(from));
		dst.pResource = readback;
		dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
		dst.PlacedFootprint.Offset = (UINT64)i * PROBE_SLOT;
		dst.PlacedFootprint.Footprint.Format = src->desc.Format;
		dst.PlacedFootprint.Footprint.Width = 1;
		dst.PlacedFootprint.Footprint.Height = 1;
		dst.PlacedFootprint.Footprint.Depth = 1;
		dst.PlacedFootprint.Footprint.RowPitch = 256;
		from.pResource = src->inner;
		from.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
		box.left = x;
		box.top = y;
		box.front = 0;
		box.right = x + 1;
		box.bottom = y + 1;
		box.back = 1;
		ID3D12GraphicsCommandList_CopyTextureRegion(l, &dst, 0, 0, 0, &from, &box);
	}
	if (umd12_own_list_run(q))
		log_texels(texel_bytes, src->desc.Format);
	else
		umd_logf("umd12 present probe: the copies could not be run on the present's queue");
}
