// SPDX-License-Identifier: MIT
//
// d3d12more's queries, immediate writes, MSAA resolves and queues (see
// d3d12more.c for the program).

#include <stdlib.h>
#include "d3d12more.h"
#include "triangle_dxbc.h"

#define MSAA_SIZE 64

// Exercise the timestamp-only path before creating a fixed-answer heap.
// The subrange spans two full batches of CPU timestamps and a tail.
static int timestamp_range(struct ctx *c)
{
	enum { first = 3, count = 65 };
	D3D12_QUERY_HEAP_DESC desc = { D3D12_QUERY_HEAP_TYPE_TIMESTAMP, first + count, 0 };
	ID3D12QueryHeap *ts;
	ID3D12Resource *seed, *rb;
	ID3D12CommandAllocator *alloc;
	ID3D12GraphicsCommandList *cl;
	UINT64 values[count + 2] = { 0 };
	UINT i, wrong = 0;
	void *p;

	values[0] = 0x13572468abcdef01ull;
	values[count + 1] = 0xfedcba9876543210ull;
	CHECK("range heap", ID3D12Device_CreateQueryHeap(c->dev, &desc, &IID_ID3D12QueryHeap, (void **)&ts));
	if (upload(c, values, sizeof(values), &seed) ||
	    util_buffer(c, &util_readback_heap, sizeof(values), D3D12_RESOURCE_FLAG_NONE,
			D3D12_RESOURCE_STATE_COPY_DEST, &rb) ||
	    util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &cl))
		return 1;
	ID3D12GraphicsCommandList_CopyBufferRegion(cl, rb, 0, seed, 0, sizeof(values));
	for (i = 0; i < count; i++)
		ID3D12GraphicsCommandList_EndQuery(cl, ts, D3D12_QUERY_TYPE_TIMESTAMP, first + i);
	ID3D12GraphicsCommandList_ResolveQueryData(cl, ts, D3D12_QUERY_TYPE_TIMESTAMP, first, count, rb, sizeof(UINT64));
	if (util_run(c, cl))
		return 1;
	CHECK("range map", ID3D12Resource_Map(rb, 0, NULL, &p));
	memcpy(values, p, sizeof(values));
	ID3D12Resource_Unmap(rb, 0, NULL);
	wrong += values[0] != 0x13572468abcdef01ull;
	wrong += values[count + 1] != 0xfedcba9876543210ull;
	for (i = 1; i <= count; i++)
		wrong += !values[i] || (i > 1 && values[i] < values[i - 1]);
	printf("timestamp range: %u wrong among %u timestamps and two guards\n", wrong, (UINT)count);
	ID3D12GraphicsCommandList_Release(cl);
	ID3D12CommandAllocator_Release(alloc);
	ID3D12Resource_Release(rb);
	ID3D12Resource_Release(seed);
	ID3D12QueryHeap_Release(ts);
	return wrong != 0;
}

// Occlusion and timestamp queries with nothing drawn between Begin and End:
// occlusion counts 0 when counted (RUXNUMD_OCCLUSION=real), else the
// stand-in's "visible" (non-zero, binary 1); timestamps are increasing,
// non-zero values.
int test_queries(struct ctx *c)
{
	D3D12_QUERY_HEAP_DESC occ_desc = { D3D12_QUERY_HEAP_TYPE_OCCLUSION, 2, 0 };
	D3D12_QUERY_HEAP_DESC ts_desc = { D3D12_QUERY_HEAP_TYPE_TIMESTAMP, 2, 0 };
	ID3D12QueryHeap *occ, *ts;
	ID3D12Resource *rb;
	ID3D12CommandAllocator *alloc;
	ID3D12GraphicsCommandList *cl;
	UINT64 values[4];
	void *p;

	if (timestamp_range(c))
		return 1;
	CHECK("occlusion heap", ID3D12Device_CreateQueryHeap(c->dev, &occ_desc, &IID_ID3D12QueryHeap, (void **)&occ));
	CHECK("timestamp heap", ID3D12Device_CreateQueryHeap(c->dev, &ts_desc, &IID_ID3D12QueryHeap, (void **)&ts));
	if (util_buffer(c, &util_readback_heap, sizeof(values), D3D12_RESOURCE_FLAG_NONE,
			D3D12_RESOURCE_STATE_COPY_DEST, &rb) ||
	    util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &cl))
		return 1;
	ID3D12GraphicsCommandList_BeginQuery(cl, occ, D3D12_QUERY_TYPE_OCCLUSION, 0);
	ID3D12GraphicsCommandList_EndQuery(cl, occ, D3D12_QUERY_TYPE_OCCLUSION, 0);
	ID3D12GraphicsCommandList_BeginQuery(cl, occ, D3D12_QUERY_TYPE_BINARY_OCCLUSION, 1);
	ID3D12GraphicsCommandList_EndQuery(cl, occ, D3D12_QUERY_TYPE_BINARY_OCCLUSION, 1);
	ID3D12GraphicsCommandList_EndQuery(cl, ts, D3D12_QUERY_TYPE_TIMESTAMP, 0);
	ID3D12GraphicsCommandList_EndQuery(cl, ts, D3D12_QUERY_TYPE_TIMESTAMP, 1);
	ID3D12GraphicsCommandList_ResolveQueryData(cl, occ, D3D12_QUERY_TYPE_OCCLUSION, 0, 1, rb, 0);
	ID3D12GraphicsCommandList_ResolveQueryData(cl, occ, D3D12_QUERY_TYPE_BINARY_OCCLUSION, 1, 1, rb, 8);
	ID3D12GraphicsCommandList_ResolveQueryData(cl, ts, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, rb, 16);
	if (util_run(c, cl))
		return 1;
	CHECK("map", ID3D12Resource_Map(rb, 0, NULL, &p));
	memcpy(values, p, sizeof(values));
	ID3D12Resource_Unmap(rb, 0, NULL);
	printf("queries: occlusion %llu, binary %llu, timestamps %llu %llu\n", (unsigned long long)values[0],
	       (unsigned long long)values[1], (unsigned long long)values[2], (unsigned long long)values[3]);
	if (util_occlusion_counted())
		return values[0] != 0 || values[1] != 0 || values[2] == 0 || values[3] < values[2];
	return values[0] == 0 || values[1] != 1 || values[2] == 0 || values[3] < values[2];
}

// Check repeated immediate writes on both sides of a command-list reset.
int test_immediate(struct ctx *c)
{
	static const UINT expect[2] = { 0xCAFEF00Du, 0x12345678u };
	D3D12_WRITEBUFFERIMMEDIATE_PARAMETER params[2];
	ID3D12Resource *buf, *rb;
	ID3D12CommandAllocator *alloc;
	ID3D12GraphicsCommandList *cl;
	ID3D12GraphicsCommandList2 *cl2;
	UINT words[64], round, i, wrong = 0;
	UINT64 base;

	if (util_buffer(c, &util_default_heap, 256, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, &buf) ||
	    util_buffer(c, &util_readback_heap, 256, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, &rb) ||
	    util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &cl))
		return 1;
	CHECK("ID3D12GraphicsCommandList2", ID3D12GraphicsCommandList_QueryInterface(cl, &IID_ID3D12GraphicsCommandList2, (void **)&cl2));
	base = ID3D12Resource_GetGPUVirtualAddress(buf);
	for (round = 0; round < 2; round++) {
		if (round) {
			CHECK("immediate allocator reset", ID3D12CommandAllocator_Reset(alloc));
			CHECK("immediate list reset", ID3D12GraphicsCommandList_Reset(cl, alloc, NULL));
			// Buffers decay to COMMON between executions.
			util_transition(cl, buf, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST);
		}
		for (i = 0; i < ARRAYSIZE(words); i += 2) {
			UINT tag = round * ARRAYSIZE(words) + i;

			params[0].Dest = base + i * sizeof(UINT);
			params[0].Value = expect[0] ^ tag;
			params[1].Dest = params[0].Dest + sizeof(UINT);
			params[1].Value = expect[1] ^ tag;
			ID3D12GraphicsCommandList2_WriteBufferImmediate(cl2, 2, params, NULL);
		}
		util_transition(cl, buf, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
		ID3D12GraphicsCommandList_CopyBufferRegion(cl, rb, 0, buf, 0, sizeof(words));
		if (util_run(c, cl) || ID3D12Fence_GetCompletedValue(c->fence) != c->fence_value ||
		    FAILED(ID3D12Device_GetDeviceRemovedReason(c->dev)) || read_words(rb, words, ARRAYSIZE(words)))
			return 1;
		if (!round)
			printf("WriteBufferImmediate: %08x %08x\n", words[0], words[1]);
		for (i = 0; i < ARRAYSIZE(words); i++)
			wrong += words[i] != (expect[i & 1] ^ (round * ARRAYSIZE(words) + (i & ~1u)));
	}
	ID3D12GraphicsCommandList2_Release(cl2);
	ID3D12GraphicsCommandList_Release(cl);
	ID3D12CommandAllocator_Release(alloc);
	ID3D12Resource_Release(rb);
	ID3D12Resource_Release(buf);
	printf("immediate reuse: %u wrong among 128 words, 64 writes, one reset\n", wrong);
	return wrong != 0;
}

// The device already has one direct queue. Exercise queue 17, then create
// a replacement after freeing a slot in the 16-entry async queue table.
int test_queue_overflow(struct ctx *c)
{
	D3D12_COMMAND_QUEUE_DESC desc = { D3D12_COMMAND_LIST_TYPE_DIRECT, 0, 0, 0 };
	ID3D12CommandQueue *queues[16] = { 0 }, *original = c->queue;
	UINT i;
	int failed = 1;

	for (i = 0; i < ARRAYSIZE(queues); i++) {
		if (FAILED(ID3D12Device_CreateCommandQueue(c->dev, &desc, &IID_ID3D12CommandQueue,
							   (void **)&queues[i]))) {
			printf("queueoverflow: could not create queue %u\n", i + 2);
			goto out;
		}
	}
	c->queue = queues[15];
	if (test_immediate(c))
		goto out;
	ID3D12CommandQueue_Release(queues[0]);
	queues[0] = NULL;
	if (FAILED(ID3D12Device_CreateCommandQueue(c->dev, &desc, &IID_ID3D12CommandQueue, (void **)&queues[0])))
		goto out;
	c->queue = queues[0];
	if (test_immediate(c))
		goto out;
	failed = 0;
	printf("queueoverflow PASS queues=17 replacement=1 words=256\n");
out:
	c->queue = original;
	for (i = 0; i < ARRAYSIZE(queues); i++)
		if (queues[i])
			ID3D12CommandQueue_Release(queues[i]);
	return failed;
}

static int texture(struct ctx *c, UINT samples, D3D12_RESOURCE_FLAGS flags, D3D12_RESOURCE_STATES state,
		   ID3D12Resource **out)
{
	D3D12_RESOURCE_DESC rd;

	memset(&rd, 0, sizeof(rd));
	rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
	rd.Width = MSAA_SIZE;
	rd.Height = MSAA_SIZE;
	rd.DepthOrArraySize = 1;
	rd.MipLevels = 1;
	rd.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
	rd.SampleDesc.Count = samples;
	rd.Flags = flags;
	CHECK("texture", ID3D12Device_CreateCommittedResource(c->dev, &util_default_heap, D3D12_HEAP_FLAG_NONE, &rd,
							      state, NULL, &IID_ID3D12Resource, (void **)out));
	return 0;
}

static void copy_to_buffer(ID3D12GraphicsCommandList *cl, ID3D12Resource *tex, ID3D12Resource *rb)
{
	D3D12_TEXTURE_COPY_LOCATION src, dst;

	memset(&src, 0, sizeof(src));
	src.pResource = tex;
	src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
	memset(&dst, 0, sizeof(dst));
	dst.pResource = rb;
	dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
	dst.PlacedFootprint.Footprint.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
	dst.PlacedFootprint.Footprint.Width = MSAA_SIZE;
	dst.PlacedFootprint.Footprint.Height = MSAA_SIZE;
	dst.PlacedFootprint.Footprint.Depth = 1;
	dst.PlacedFootprint.Footprint.RowPitch = MSAA_SIZE * 4;
	ID3D12GraphicsCommandList_CopyTextureRegion(cl, &dst, 0, 0, 0, &src, NULL);
}

// A 4x target cleared red, resolved whole with ResolveSubresource and with
// ResolveSubresourceRegion; the middle texel of each result must be red.
int test_resolve(struct ctx *c)
{
	D3D12_DESCRIPTOR_HEAP_DESC rtv_hd = { D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 1, 0, 0 };
	const float red[4] = { 1.0f, 0.0f, 0.0f, 1.0f };
	ID3D12DescriptorHeap *rtv_heap;
	ID3D12Resource *msaa, *one, *two, *rb1, *rb2;
	ID3D12CommandAllocator *alloc;
	ID3D12GraphicsCommandList *cl;
	ID3D12GraphicsCommandList1 *cl1;
	D3D12_FEATURE_DATA_D3D12_OPTIONS2 o2;
	D3D12_CPU_DESCRIPTOR_HANDLE rtv;
	UINT a[MSAA_SIZE * MSAA_SIZE], b[MSAA_SIZE * MSAA_SIZE], mid = (MSAA_SIZE / 2) * MSAA_SIZE + MSAA_SIZE / 2;

	CHECK("RTV heap", ID3D12Device_CreateDescriptorHeap(c->dev, &rtv_hd, &IID_ID3D12DescriptorHeap, (void **)&rtv_heap));
	rtv = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(rtv_heap);
	if (texture(c, 4, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET, &msaa) ||
	    texture(c, 1, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_RESOLVE_DEST, &one) ||
	    texture(c, 1, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_RESOLVE_DEST, &two) ||
	    util_buffer(c, &util_readback_heap, sizeof(a), D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, &rb1) ||
	    util_buffer(c, &util_readback_heap, sizeof(b), D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, &rb2) ||
	    util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &cl))
		return 1;
	ID3D12Device_CreateRenderTargetView(c->dev, msaa, NULL, rtv);
	ID3D12GraphicsCommandList_ClearRenderTargetView(cl, rtv, red, 0, NULL);
	util_transition(cl, msaa, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_RESOLVE_SOURCE);
	ID3D12GraphicsCommandList_ResolveSubresource(cl, one, 0, msaa, 0, DXGI_FORMAT_R8G8B8A8_UNORM);
	// The runtime takes ResolveSubresourceRegion only with programmable
	// sample positions (a list using it without them fails to close);
	// without them the second target gets the plain resolve as well.
	memset(&o2, 0, sizeof(o2));
	ID3D12Device_CheckFeatureSupport(c->dev, D3D12_FEATURE_D3D12_OPTIONS2, &o2, sizeof(o2));
	if (o2.ProgrammableSamplePositionsTier) {
		CHECK("ID3D12GraphicsCommandList1",
		      ID3D12GraphicsCommandList_QueryInterface(cl, &IID_ID3D12GraphicsCommandList1, (void **)&cl1));
		ID3D12GraphicsCommandList1_ResolveSubresourceRegion(cl1, two, 0, 0, 0, msaa, 0, NULL,
								    DXGI_FORMAT_R8G8B8A8_UNORM,
								    D3D12_RESOLVE_MODE_AVERAGE);
		ID3D12GraphicsCommandList1_Release(cl1);
	} else {
		ID3D12GraphicsCommandList_ResolveSubresource(cl, two, 0, msaa, 0, DXGI_FORMAT_R8G8B8A8_UNORM);
	}
	util_transition(cl, one, D3D12_RESOURCE_STATE_RESOLVE_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
	util_transition(cl, two, D3D12_RESOURCE_STATE_RESOLVE_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
	copy_to_buffer(cl, one, rb1);
	copy_to_buffer(cl, two, rb2);
	if (util_run(c, cl) || read_words(rb1, a, MSAA_SIZE * MSAA_SIZE) || read_words(rb2, b, MSAA_SIZE * MSAA_SIZE))
		return 1;
	printf("resolve: ResolveSubresource %08x, %s %08x (want ff0000ff)\n", a[mid],
	       o2.ProgrammableSamplePositionsTier ? "ResolveSubresourceRegion" : "ResolveSubresource again", b[mid]);
	return a[mid] != 0xff0000ffu || b[mid] != 0xff0000ffu;
}

// A placed buffer on a default heap, written by a compute queue; a copy
// queue waits on the compute queue's fence and copies it into a placed
// buffer on a readback heap; the CPU waits on the copy queue's fence.
int test_queues(struct ctx *c)
{
	D3D12_COMMAND_QUEUE_DESC cqd = { D3D12_COMMAND_LIST_TYPE_COMPUTE, 0, 0, 0 };
	D3D12_COMMAND_QUEUE_DESC xqd = { D3D12_COMMAND_LIST_TYPE_COPY, 0, 0, 0 };
	D3D12_HEAP_DESC hd;
	D3D12_RESOURCE_DESC rd;
	ID3D12CommandQueue *cq, *xq;
	ID3D12Fence *f;
	ID3D12Heap *def_heap, *rb_heap;
	ID3D12Resource *buf, *rb;
	ID3D12CommandAllocator *ca, *xa;
	ID3D12GraphicsCommandList *ccl, *xcl;
	ID3D12DescriptorHeap *heap;
	ID3D12PipelineState *pso;
	ID3D12CommandList *list;
	const UINT64 done = 0x100000002ull;
	UINT words[WORDS + 2], *mapped;
	UINT64 completed;
	int wrong;

	CHECK("compute queue", ID3D12Device_CreateCommandQueue(c->dev, &cqd, &IID_ID3D12CommandQueue, (void **)&cq));
	CHECK("copy queue", ID3D12Device_CreateCommandQueue(c->dev, &xqd, &IID_ID3D12CommandQueue, (void **)&xq));
	CHECK("fence", ID3D12Device_CreateFence(c->dev, 0, D3D12_FENCE_FLAG_NONE, &IID_ID3D12Fence, (void **)&f));
	memset(&hd, 0, sizeof(hd));
	hd.SizeInBytes = 65536;
	hd.Properties = util_default_heap;
	hd.Flags = D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS;
	CHECK("default heap", ID3D12Device_CreateHeap(c->dev, &hd, &IID_ID3D12Heap, (void **)&def_heap));
	hd.Properties = util_readback_heap;
	CHECK("readback heap", ID3D12Device_CreateHeap(c->dev, &hd, &IID_ID3D12Heap, (void **)&rb_heap));
	util_buffer_desc(&rd, WORDS * 4, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
	CHECK("placed UAV buffer", ID3D12Device_CreatePlacedResource(c->dev, def_heap, 0, &rd, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
								    NULL, &IID_ID3D12Resource, (void **)&buf));
	util_buffer_desc(&rd, sizeof(words), D3D12_RESOURCE_FLAG_NONE);
	CHECK("placed readback buffer", ID3D12Device_CreatePlacedResource(c->dev, rb_heap, 0, &rd, D3D12_RESOURCE_STATE_COPY_DEST,
									 NULL, &IID_ID3D12Resource, (void **)&rb));
	CHECK("map guards", ID3D12Resource_Map(rb, 0, NULL, (void **)&mapped));
	memset(mapped, 0xa5, sizeof(words));
	ID3D12Resource_Unmap(rb, 0, NULL);
	if (util_list(c, D3D12_COMMAND_LIST_TYPE_COMPUTE, &ca, &ccl) || bind_compute(c, ccl, buf, &heap, &pso) ||
	    util_list(c, D3D12_COMMAND_LIST_TYPE_COPY, &xa, &xcl))
		return 1;
	ID3D12GraphicsCommandList_Dispatch(ccl, GROUPS, 1, 1);
	CHECK("compute Close", ID3D12GraphicsCommandList_Close(ccl));
	ID3D12GraphicsCommandList_CopyBufferRegion(xcl, rb, sizeof(UINT), buf, 0, WORDS * 4);
	CHECK("copy Close", ID3D12GraphicsCommandList_Close(xcl));

	list = (ID3D12CommandList *)ccl;
	ID3D12CommandQueue_ExecuteCommandLists(cq, 1, &list);
	CHECK("compute Signal", ID3D12CommandQueue_Signal(cq, f, done - 1));
	CHECK("copy Wait", ID3D12CommandQueue_Wait(xq, f, done - 1));
	list = (ID3D12CommandList *)xcl;
	ID3D12CommandQueue_ExecuteCommandLists(xq, 1, &list);
	CHECK("copy Signal", ID3D12CommandQueue_Signal(xq, f, done));
	if (util_wait(f, done, c->event) || read_words(rb, words, ARRAYSIZE(words)))
		return 1;
	completed = ID3D12Fence_GetCompletedValue(f);
	CHECK("queue device", ID3D12Device_GetDeviceRemovedReason(c->dev));
	wrong = wrong_indices(words + 1);
	printf("queues: fence=%llu guards=%08x,%08x\n", completed, words[0], words[WORDS + 1]);
	printf("queues: compute then copy across a fence, placed buffers: %d of %d words wrong\n", wrong, WORDS);
	return wrong || completed != done || words[0] != 0xa5a5a5a5u || words[WORDS + 1] != 0xa5a5a5a5u;
}


// Copy the second upload tile to the second reserved tile. Inspect that
// tile both directly and via CopyTiles so inverse offset bugs cannot cancel.
int test_copy_tiles(struct ctx *c)
{
	enum { TILE = 65536, N = TILE / sizeof(UINT) };
	D3D12_HEAP_DESC hd = { 0 };
	D3D12_RESOURCE_DESC rd;
	D3D12_TILED_RESOURCE_COORDINATE start = { 1, 0, 0, 0 };
	D3D12_TILE_REGION_SIZE size = { 1, FALSE, 0, 0, 0 };
	D3D12_TILE_RANGE_FLAGS flags = D3D12_TILE_RANGE_FLAG_NONE;
	UINT offset = 0, count = 1, total = 0, i, *map, wrong = 0;
	ID3D12Heap *heap;
	ID3D12Resource *buf, *src, *rb;
	ID3D12CommandAllocator *alloc;
	ID3D12GraphicsCommandList *cl;

	util_buffer_desc(&rd, 2 * TILE, D3D12_RESOURCE_FLAG_NONE);
	CHECK("reserved buffer", ID3D12Device_CreateReservedResource(c->dev, &rd, D3D12_RESOURCE_STATE_COPY_DEST,
								     NULL, &IID_ID3D12Resource, (void **)&buf));
	ID3D12Device_GetResourceTiling(c->dev, buf, &total, NULL, NULL, NULL, 0, NULL);
	hd.SizeInBytes = TILE;
	hd.Properties = util_default_heap;
	hd.Flags = D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS;
	CHECK("tile heap", ID3D12Device_CreateHeap(c->dev, &hd, &IID_ID3D12Heap, (void **)&heap));
	ID3D12CommandQueue_UpdateTileMappings(c->queue, buf, 1, &start, &size, heap, 1, &flags, &offset, &count,
					      D3D12_TILE_MAPPING_FLAG_NONE);
	if (util_buffer(c, &util_upload_heap, 2 * TILE, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ, &src) ||
	    util_buffer(c, &util_readback_heap, 4 * TILE, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, &rb) ||
	    util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &cl))
		return 1;
	CHECK("tile upload", ID3D12Resource_Map(src, 0, NULL, (void **)&map));
	for (i = 0; i < 2 * N; i++)
		map[i] = 0x12340000u + i;
	ID3D12Resource_Unmap(src, 0, NULL);
	CHECK("tile guards", ID3D12Resource_Map(rb, 0, NULL, (void **)&map));
	memset(map, 0xa5, 4 * TILE);
	ID3D12Resource_Unmap(rb, 0, NULL);
	ID3D12GraphicsCommandList_CopyTiles(cl, buf, &start, &size, src, TILE,
					    D3D12_TILE_COPY_FLAG_LINEAR_BUFFER_TO_SWIZZLED_TILED_RESOURCE);
	util_transition(cl, buf, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
	ID3D12GraphicsCommandList_CopyBufferRegion(cl, rb, TILE, buf, TILE, TILE);
	ID3D12GraphicsCommandList_CopyTiles(cl, buf, &start, &size, rb, 2 * TILE,
					    D3D12_TILE_COPY_FLAG_SWIZZLED_TILED_RESOURCE_TO_LINEAR_BUFFER);
	if (util_run(c, cl))
		return 1;
	CHECK("tile device", ID3D12Device_GetDeviceRemovedReason(c->dev));
	CHECK("tile readback", ID3D12Resource_Map(rb, 0, NULL, (void **)&map));
	for (i = 0; i < 4 * N; i++) {
		UINT expected = i < N || i >= 3 * N ? 0xa5a5a5a5u : 0x12340000u + N + i % N;
		if (map[i] != expected && !wrong++)
			printf("tiles: word %u got %08x expected %08x\n", i, map[i], expected);
	}
	ID3D12Resource_Unmap(rb, 0, NULL);
	ID3D12GraphicsCommandList_Release(cl);
	ID3D12CommandAllocator_Release(alloc);
	ID3D12Resource_Release(rb);
	ID3D12Resource_Release(src);
	ID3D12Resource_Release(buf);
	ID3D12Heap_Release(heap);
	printf("tiles: reserved=%u checked=%u wrong=%u\n", total, (UINT)(4 * N), wrong);
	return total != 2 || wrong;
}

// The first column uses an ordinary upload or a vertical pair of tiles.
// Check the left column against the whole image and read the right column
// independently, so inverse addressing errors cannot cancel.
int test_tile_texture(struct ctx *c, BOOL columns)
{
	enum { TILE = D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES, N = TILE / sizeof(UINT),
	       SIDE = 128, W = SIDE * 3, H = SIDE * 2 };
	const UINT checked = (columns ? 18 : 15) * N;
	D3D12_RESOURCE_DESC rd = { 0 };
	D3D12_HEAP_DESC hd = { 0 };
	D3D12_TILE_SHAPE shape = { 0 };
	D3D12_TILED_RESOURCE_COORDINATE origin = { 0 }, start = { 1, 0, 0, 0 };
	D3D12_TILE_REGION_SIZE all = { 6, FALSE, 0, 0, 0 }, box = { 4, TRUE, 2, 2, 1 };
	D3D12_TILE_REGION_SIZE column = { 2, TRUE, 1, 2, 1 };
	D3D12_TILED_RESOURCE_COORDINATE right = { 2, 0, 0, 0 };
	D3D12_TILE_RANGE_FLAGS flags = D3D12_TILE_RANGE_FLAG_NONE;
	D3D12_TEXTURE_COPY_LOCATION tex = { 0 }, linear = { 0 };
	UINT total = 0, offset = 0, i, *map, wrong = 0;
	ID3D12Heap *heap;
	ID3D12Resource *image, *src, *rb;
	ID3D12CommandAllocator *alloc;
	ID3D12GraphicsCommandList *cl;

	rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
	rd.Width = W;
	rd.Height = H;
	rd.DepthOrArraySize = rd.MipLevels = 1;
	rd.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
	rd.SampleDesc.Count = 1;
	rd.Layout = D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE;
	CHECK("reserved texture", ID3D12Device_CreateReservedResource(c->dev, &rd, D3D12_RESOURCE_STATE_COPY_DEST,
								      NULL, &IID_ID3D12Resource, (void **)&image));
	ID3D12Device_GetResourceTiling(c->dev, image, &total, NULL, &shape, NULL, 0, NULL);
	if (total != all.NumTiles || shape.WidthInTexels != SIDE || shape.HeightInTexels != SIDE || shape.DepthInTexels != 1) {
		printf("tiletexture: unexpected tiling %u tiles %ux%ux%u\n", total, shape.WidthInTexels,
		       shape.HeightInTexels, shape.DepthInTexels);
		ID3D12Resource_Release(image);
		return 1;
	}
	hd.SizeInBytes = total * TILE;
	hd.Properties = util_default_heap;
	hd.Flags = D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES;
	CHECK("texture tile heap", ID3D12Device_CreateHeap(c->dev, &hd, &IID_ID3D12Heap, (void **)&heap));
	ID3D12CommandQueue_UpdateTileMappings(c->queue, image, 1, &origin, &all, heap, 1, &flags, &offset, &total,
					      D3D12_TILE_MAPPING_FLAG_NONE);
	if (util_buffer(c, &util_upload_heap, total * TILE, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ, &src) ||
	    util_buffer(c, &util_readback_heap, checked * sizeof(UINT), D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, &rb) ||
	    util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &cl))
		return 1;
	CHECK("texture tile upload", ID3D12Resource_Map(src, 0, NULL, (void **)&map));
	for (i = 0; i < W * H; i++) {
		UINT tile = i / N;
		UINT x = i % SIDE + (tile < 2 ? 0 : (1 + tile % 2) * SIDE);
		UINT y = i % N / SIDE + (tile < 2 ? tile : (tile - 2) / 2) * SIDE;

		map[i] = 0xff000000u | (y << 16) | x;
	}
	ID3D12Resource_Unmap(src, 0, NULL);
	CHECK("texture tile guards", ID3D12Resource_Map(rb, 0, NULL, (void **)&map));
	memset(map, 0xa5, checked * sizeof(UINT));
	ID3D12Resource_Unmap(rb, 0, NULL);

	tex.pResource = image;
	tex.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
	linear.pResource = src;
	linear.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
	linear.PlacedFootprint.Footprint = (D3D12_SUBRESOURCE_FOOTPRINT){ rd.Format, SIDE, H, 1, SIDE * sizeof(UINT) };
	if (columns)
		ID3D12GraphicsCommandList_CopyTiles(cl, image, &origin, &column, src, 0,
						    D3D12_TILE_COPY_FLAG_LINEAR_BUFFER_TO_SWIZZLED_TILED_RESOURCE);
	else
		ID3D12GraphicsCommandList_CopyTextureRegion(cl, &tex, 0, 0, 0, &linear, NULL);
	ID3D12GraphicsCommandList_CopyTiles(cl, image, &start, &box, src, 2 * TILE,
					    D3D12_TILE_COPY_FLAG_LINEAR_BUFFER_TO_SWIZZLED_TILED_RESOURCE);
	util_transition(cl, image, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
	linear.pResource = rb;
	linear.PlacedFootprint.Offset = TILE;
	linear.PlacedFootprint.Footprint.Width = W;
	linear.PlacedFootprint.Footprint.RowPitch = W * sizeof(UINT);
	ID3D12GraphicsCommandList_CopyTextureRegion(cl, &linear, 0, 0, 0, &tex, NULL);
	ID3D12GraphicsCommandList_CopyTiles(cl, image, &origin, &all, rb, 8 * TILE,
					    D3D12_TILE_COPY_FLAG_SWIZZLED_TILED_RESOURCE_TO_LINEAR_BUFFER);
	if (columns)
		ID3D12GraphicsCommandList_CopyTiles(cl, image, &right, &column, rb, 15 * TILE,
						    D3D12_TILE_COPY_FLAG_SWIZZLED_TILED_RESOURCE_TO_LINEAR_BUFFER);
	if (util_run(c, cl))
		return 1;
	CHECK("texture tile device", ID3D12Device_GetDeviceRemovedReason(c->dev));
	CHECK("texture tile readback", ID3D12Resource_Map(rb, 0, NULL, (void **)&map));
	for (i = 0; i < checked; i++) {
		UINT expected = 0xa5a5a5a5u;

		if (i >= N && i < 7 * N) {
			UINT p = i - N;
			expected = 0xff000000u | ((p / W) << 16) | (p % W);
		} else if (i >= 8 * N && i < 14 * N) {
			UINT tile = i / N - 8;
			UINT x = tile % 3 * SIDE + i % SIDE, y = tile / 3 * SIDE + i % N / SIDE;
			expected = 0xff000000u | (y << 16) | x;
		} else if (i >= 15 * N && i < 17 * N) {
			UINT p = i - 15 * N;
			expected = 0xff000000u | ((p / SIDE) << 16) | (2 * SIDE + p % SIDE);
		}
		if (map[i] != expected && !wrong++)
			printf("tiletexture: word %u got %08x expected %08x\n", i, map[i], expected);
	}
	ID3D12Resource_Unmap(rb, 0, NULL);
	ID3D12GraphicsCommandList_Release(cl);
	ID3D12CommandAllocator_Release(alloc);
	ID3D12Resource_Release(rb);
	ID3D12Resource_Release(src);
	ID3D12Resource_Release(image);
	ID3D12Heap_Release(heap);
	if (wrong)
		return 1;
	printf("%s PASS format=%u width=%u height=%u upload_tiles=%u readback_tiles=%u checked_words=%u\n",
	       columns ? "tilecolumns" : "tiletexture", (UINT)rd.Format, (UINT)W, (UINT)H,
	       box.NumTiles + (columns ? column.NumTiles : 0), all.NumTiles + (columns ? column.NumTiles : 0), checked);
	return 0;
}

struct remap_test {
	ID3D12Heap *heap;
	ID3D12Resource *image, *src, *rb;
	ID3D12CommandAllocator *alloc;
	ID3D12GraphicsCommandList *cl;
};

// Use the very same heap tile before and after the NULL mapping. There
// are no aliases or intervening writes. Keep the texture in COMMON at
// each mapping change and fence each phase before starting the next.
static int remap_run(struct ctx *c, struct remap_test *t)
{
	enum { SIDE = 128, W = SIDE * 3, H = SIDE * 2, TARGET = 4, PHASES = 3,
	       GUARD = D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT / sizeof(UINT),
	       STRIDE = W * H + 2 * GUARD, CHECKED = PHASES * STRIDE };
	D3D12_FEATURE_DATA_D3D12_OPTIONS options = { 0 };
	D3D12_RESOURCE_DESC rd = { 0 };
	D3D12_HEAP_DESC hd = { 0 };
	D3D12_TILE_SHAPE shape = { 0 };
	D3D12_TEXTURE_COPY_LOCATION tex = { 0 }, linear = { 0 };
	UINT total = 0, *map, i, phase, wrong = 0;

	CHECK("tileremap options", ID3D12Device_CheckFeatureSupport(c->dev, D3D12_FEATURE_D3D12_OPTIONS, &options, sizeof(options)));
	if (options.TiledResourcesTier < D3D12_TILED_RESOURCES_TIER_2) {
		printf("tileremap: NULL reads require tier 2, got %u\n", (UINT)options.TiledResourcesTier);
		return 1;
	}
	rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
	rd.Width = W;
	rd.Height = H;
	rd.DepthOrArraySize = rd.MipLevels = 1;
	rd.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
	rd.SampleDesc.Count = 1;
	rd.Layout = D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE;
	CHECK("tileremap texture", ID3D12Device_CreateReservedResource(c->dev, &rd, D3D12_RESOURCE_STATE_COMMON,
								      NULL, &IID_ID3D12Resource, (void **)&t->image));
	ID3D12Device_GetResourceTiling(c->dev, t->image, &total, NULL, &shape, NULL, 0, NULL);
	if (total != 6 || shape.WidthInTexels != SIDE || shape.HeightInTexels != SIDE || shape.DepthInTexels != 1) {
		printf("tileremap: unexpected tiling %u tiles %ux%ux%u\n", total, shape.WidthInTexels,
		       shape.HeightInTexels, shape.DepthInTexels);
		return 1;
	}
	hd.SizeInBytes = total * D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES;
	hd.Properties = util_default_heap;
	hd.Flags = D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES;
	CHECK("tileremap heap", ID3D12Device_CreateHeap(c->dev, &hd, &IID_ID3D12Heap, (void **)&t->heap));
	if (util_buffer(c, &util_upload_heap, W * H * sizeof(UINT), D3D12_RESOURCE_FLAG_NONE,
			D3D12_RESOURCE_STATE_GENERIC_READ, &t->src) ||
	    util_buffer(c, &util_readback_heap, CHECKED * sizeof(UINT), D3D12_RESOURCE_FLAG_NONE,
			D3D12_RESOURCE_STATE_COPY_DEST, &t->rb) ||
	    util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &t->alloc, &t->cl))
		return 1;
	CHECK("tileremap upload", ID3D12Resource_Map(t->src, 0, NULL, (void **)&map));
	for (i = 0; i < W * H; i++)
		map[i] = 0xff000000u | i;
	ID3D12Resource_Unmap(t->src, 0, NULL);
	CHECK("tileremap guards", ID3D12Resource_Map(t->rb, 0, NULL, (void **)&map));
	memset(map, 0xa5, CHECKED * sizeof(UINT));
	ID3D12Resource_Unmap(t->rb, 0, NULL);

	tex.pResource = t->image;
	tex.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
	linear.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
	linear.PlacedFootprint.Footprint = (D3D12_SUBRESOURCE_FOOTPRINT){ rd.Format, W, H, 1, W * sizeof(UINT) };
	for (phase = 0; phase < PHASES; phase++) {
		UINT offset = phase ? TARGET : 0, count = phase ? 1 : total;
		D3D12_TILED_RESOURCE_COORDINATE start = { offset % 3, offset / 3, 0, 0 };
		D3D12_TILE_REGION_SIZE size = { count, FALSE, 0, 0, 0 };
		D3D12_TILE_RANGE_FLAGS flags = phase == 1 ? D3D12_TILE_RANGE_FLAG_NULL : D3D12_TILE_RANGE_FLAG_NONE;

		if (phase) {
			CHECK("tileremap allocator", ID3D12CommandAllocator_Reset(t->alloc));
			CHECK("tileremap list", ID3D12GraphicsCommandList_Reset(t->cl, t->alloc, NULL));
		}
		ID3D12CommandQueue_UpdateTileMappings(c->queue, t->image, 1, &start, &size, phase == 1 ? NULL : t->heap,
						      1, &flags, phase == 1 ? NULL : &offset, &count, D3D12_TILE_MAPPING_FLAG_NONE);
		if (!phase) {
			linear.pResource = t->src;
			util_transition(t->cl, t->image, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST);
			ID3D12GraphicsCommandList_CopyTextureRegion(t->cl, &tex, 0, 0, 0, &linear, NULL);
		}
		util_transition(t->cl, t->image, phase ? D3D12_RESOURCE_STATE_COMMON : D3D12_RESOURCE_STATE_COPY_DEST,
				D3D12_RESOURCE_STATE_COPY_SOURCE);
		linear.pResource = t->rb;
		linear.PlacedFootprint.Offset = (phase * STRIDE + GUARD) * sizeof(UINT);
		ID3D12GraphicsCommandList_CopyTextureRegion(t->cl, &linear, 0, 0, 0, &tex, NULL);
		util_transition(t->cl, t->image, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON);
		if (util_run(c, t->cl))
			return 1;
		CHECK("tileremap device", ID3D12Device_GetDeviceRemovedReason(c->dev));
	}
	CHECK("tileremap readback", ID3D12Resource_Map(t->rb, 0, NULL, (void **)&map));
	for (i = 0; i < CHECKED; i++) {
		UINT p = i % STRIDE, expected = 0xa5a5a5a5u;

		if (p >= GUARD && p < GUARD + W * H) {
			p -= GUARD;
			expected = 0xff000000u | p;
			if (i / STRIDE == 1 && (p / W / SIDE) * 3 + p % W / SIDE == TARGET)
				expected = 0;
		}
		if (map[i] != expected && !wrong++)
			printf("tileremap: phase %u word %u got %08x expected %08x\n", i / STRIDE, i % STRIDE, map[i], expected);
	}
	ID3D12Resource_Unmap(t->rb, 0, NULL);
	printf("tileremap %s format=%u width=%u height=%u tile=%u phases=%u checked_words=%u wrong=%u\n",
	       wrong ? "FAIL" : "PASS", (UINT)rd.Format, (UINT)W, (UINT)H, (UINT)TARGET, (UINT)PHASES, (UINT)CHECKED, wrong);
	return wrong != 0;
}

int test_tile_remap(struct ctx *c)
{
	struct remap_test t = { 0 };
	int failed = remap_run(c, &t);

	if (t.cl)
		ID3D12GraphicsCommandList_Release(t.cl);
	if (t.alloc)
		ID3D12CommandAllocator_Release(t.alloc);
	if (t.rb)
		ID3D12Resource_Release(t.rb);
	if (t.src)
		ID3D12Resource_Release(t.src);
	if (t.image)
		ID3D12Resource_Release(t.image);
	if (t.heap)
		ID3D12Heap_Release(t.heap);
	return failed;
}

// Both locations are pitched buffer footprints. Copy two boxes with
// opposite pitch ratios and a dense region, then inspect every padding
// word as well as the three destinations.
int test_footprints(struct ctx *c)
{
	enum { BYTES = 16384, N = BYTES / sizeof(UINT) };
	ID3D12Resource *src, *rb;
	ID3D12CommandAllocator *alloc;
	ID3D12GraphicsCommandList *cl;
	D3D12_TEXTURE_COPY_LOCATION s = { 0 }, t = { 0 };
	D3D12_BOX first = { 3, 1, 0, 16, 4, 1 }, second = { 5, 2, 0, 12, 6, 1 };
	UINT *map, i, y, wrong = 0, expected[N];

	if (util_buffer(c, &util_upload_heap, BYTES, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ, &src) ||
	    util_buffer(c, &util_readback_heap, BYTES, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, &rb) ||
	    util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &cl))
		return 1;
	CHECK("footprint upload", ID3D12Resource_Map(src, 0, NULL, (void **)&map));
	for (i = 0; i < N; i++)
		map[i] = 0x71230000u + i;
	memset(expected, 0xa5, sizeof(expected));
	for (y = 0; y < 3; y++)
		memcpy(&expected[256 + (2 + y) * 128 + 7], &map[128 + (1 + y) * 64 + 3], 13 * sizeof(UINT));
	for (y = 0; y < 4; y++)
		memcpy(&expected[1536 + (1 + y) * 64 + 9], &map[1024 + (2 + y) * 128 + 5], 7 * sizeof(UINT));
	memcpy(&expected[2560], &map[2048], 256 * sizeof(UINT));
	ID3D12Resource_Unmap(src, 0, NULL);
	CHECK("footprint guards", ID3D12Resource_Map(rb, 0, NULL, (void **)&map));
	memset(map, 0xa5, BYTES);
	ID3D12Resource_Unmap(rb, 0, NULL);

	s.Type = t.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
	s.pResource = src;
	t.pResource = rb;
	s.PlacedFootprint = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT){ 512, { DXGI_FORMAT_R8G8B8A8_UNORM, 48, 6, 1, 256 } };
	t.PlacedFootprint = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT){ 1024, { DXGI_FORMAT_R8G8B8A8_UNORM, 80, 6, 1, 512 } };
	ID3D12GraphicsCommandList_CopyTextureRegion(cl, &t, 7, 2, 0, &s, &first);
	s.PlacedFootprint = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT){ 4096, { DXGI_FORMAT_R8G8B8A8_UNORM, 80, 6, 1, 512 } };
	t.PlacedFootprint = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT){ 6144, { DXGI_FORMAT_R8G8B8A8_UNORM, 48, 6, 1, 256 } };
	ID3D12GraphicsCommandList_CopyTextureRegion(cl, &t, 9, 1, 0, &s, &second);
	s.PlacedFootprint = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT){ 8192, { DXGI_FORMAT_R8G8B8A8_UNORM, 64, 4, 1, 256 } };
	t.PlacedFootprint = s.PlacedFootprint;
	t.PlacedFootprint.Offset = 10240;
	ID3D12GraphicsCommandList_CopyTextureRegion(cl, &t, 0, 0, 0, &s, NULL);
	if (util_run(c, cl))
		return 1;
	CHECK("footprint device", ID3D12Device_GetDeviceRemovedReason(c->dev));
	CHECK("footprint readback", ID3D12Resource_Map(rb, 0, NULL, (void **)&map));
	for (i = 0; i < N; i++)
		if (map[i] != expected[i] && !wrong++)
			printf("footprints: word %u got %08x expected %08x\n", i, map[i], expected[i]);
	ID3D12Resource_Unmap(rb, 0, NULL);
	ID3D12GraphicsCommandList_Release(cl);
	ID3D12CommandAllocator_Release(alloc);
	ID3D12Resource_Release(rb);
	ID3D12Resource_Release(src);
	printf("footprints format=28 boxes=2 dense=1 copied_words=323 checked_words=%u wrong=%u\n", (UINT)N, wrong);
	return wrong != 0;
}

// A pipeline library: made empty, a compute pipeline stored and found
// again, serialized and made again from its own blob; a blob that is not
// one is refused (version mismatch or not found), never taken.
int test_pipeline_library(struct ctx *c)
{
	static const UCHAR garbage[64] = { 1, 2, 3, 4 };
	D3D12_COMPUTE_PIPELINE_STATE_DESC pd;
	ID3D12Device1 *dev1;
	ID3D12PipelineLibrary *lib, *again, *bad = NULL;
	ID3D12PipelineState *pso, *loaded = NULL, *missing = NULL;
	SIZE_T size;
	void *blob;
	HRESULT hr, found, absent, from_blob, from_garbage;

	CHECK("ID3D12Device1", ID3D12Device_QueryInterface(c->dev, &IID_ID3D12Device1, (void **)&dev1));
	hr = ID3D12Device1_CreatePipelineLibrary(dev1, NULL, 0, &IID_ID3D12PipelineLibrary, (void **)&lib);
	if (hr == E_NOTIMPL || hr == DXGI_ERROR_UNSUPPORTED) {
		// DXMT on its own (no driver) has no pipeline libraries.
		printf("pipeline library: not offered by this device (%08lx), skipped\n", (unsigned long)hr);
		ID3D12Device1_Release(dev1);
		return 0;
	}
	CHECK("CreatePipelineLibrary (empty)", hr);
	memset(&pd, 0, sizeof(pd));
	pd.pRootSignature = uav_rs;
	pd.CS.pShaderBytecode = compute_cs_dxbc;
	pd.CS.BytecodeLength = sizeof(compute_cs_dxbc);
	CHECK("compute PSO", ID3D12Device_CreateComputePipelineState(c->dev, &pd, &IID_ID3D12PipelineState, (void **)&pso));
	CHECK("StorePipeline", ID3D12PipelineLibrary_StorePipeline(lib, L"index", pso));
	found = ID3D12PipelineLibrary_LoadComputePipeline(lib, L"index", &pd, &IID_ID3D12PipelineState, (void **)&loaded);
	absent = ID3D12PipelineLibrary_LoadComputePipeline(lib, L"absent", &pd, &IID_ID3D12PipelineState, (void **)&missing);
	size = ID3D12PipelineLibrary_GetSerializedSize(lib);
	blob = malloc(size ? size : 1);
	CHECK("Serialize", ID3D12PipelineLibrary_Serialize(lib, blob, size));
	from_blob = ID3D12Device1_CreatePipelineLibrary(dev1, blob, size, &IID_ID3D12PipelineLibrary, (void **)&again);
	from_garbage = ID3D12Device1_CreatePipelineLibrary(dev1, garbage, sizeof(garbage), &IID_ID3D12PipelineLibrary,
							   (void **)&bad);
	printf("pipeline library: load stored %08lx, load absent %08lx, %lu bytes serialized, made again %08lx, "
	       "from a foreign blob %08lx\n", (unsigned long)found, (unsigned long)absent, (unsigned long)size,
	       (unsigned long)from_blob, (unsigned long)from_garbage);
	free(blob);
	if (loaded)
		ID3D12PipelineState_Release(loaded);
	if (SUCCEEDED(from_blob))
		ID3D12PipelineLibrary_Release(again);
	if (bad)
		ID3D12PipelineLibrary_Release(bad);
	ID3D12PipelineLibrary_Release(lib);
	ID3D12Device1_Release(dev1);
	return FAILED(found) || absent != E_INVALIDARG || FAILED(from_blob) || SUCCEEDED(from_garbage);
}
