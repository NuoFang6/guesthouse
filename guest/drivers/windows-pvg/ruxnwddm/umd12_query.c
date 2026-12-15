// SPDX-License-Identifier: MIT
//
// Queries and the smaller command-list calls of the newer tables.
//
// The first heap needing fixed answers creates the shared upload buffer
// that ResolveQueryData copies from. Occlusion queries answer visible
// (many samples, binary 1), so occlusion culling draws everything.
// Pipeline and stream-output statistics are zeros. With
// RUXNUMD_OCCLUSION=real occlusion queries go to the inner DXMT device,
// which counts samples into dedicated visibility result buffers. Queries
// spanning render passes can still return a conservative visible answer.
// Timestamps use DXMT's counter heap when supported. Otherwise
// WriteBufferImmediate writes the guest's performance counter values
// collected when recording EndQuery.
//
// WriteBufferImmediate goes to DXMT's own (a blit of the values; markers
// are written like plain values). ResolveSubresourceRegion of a whole
// subresource becomes ResolveSubresource; a part of one is logged and left
// out. Depth bounds are not reported and ignored.

#include "umd12.h"

#define REGION_BYTES		65536	// one region of fixed answers
#define ANSWER_REGIONS		3
#define REGION_OCCLUSION	0	// UINT64 OCCLUSION_SAMPLES each
#define REGION_BINARY		1	// UINT64 1 each
#define REGION_ZERO		2
#define OCCLUSION_SAMPLES	0x10000ull
// Apple AGX MTL4CounterHeap rejects heaps larger than 4096 entries and
// fails the Kosmodrom ring; fall back to CPU QPC timestamps above that.
#define MTL4_COUNTER_HEAP_MAX	4096u

static UMD12_COMMAND_LIST *cl_of(D3D12DDI_HCOMMANDLIST h)
{
	return h.pDrvPrivate;
}

// The buffer of fixed answers, in an upload heap, written once.
static HRESULT create_answers(UMD12_DEVICE *dev)
{
	D3D12_HEAP_PROPERTIES hp = { D3D12_HEAP_TYPE_UPLOAD, D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
				     D3D12_MEMORY_POOL_UNKNOWN, 1, 1 };
	D3D12_RESOURCE_DESC rd;
	ID3D12Resource *answers = NULL;
	UINT64 *words;
	UINT i, per_region = REGION_BYTES / sizeof(UINT64);
	HRESULT hr;

	umd_zero(&rd, sizeof(rd));
	rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
	rd.Width = (UINT64)REGION_BYTES * ANSWER_REGIONS;
	rd.Height = 1;
	rd.DepthOrArraySize = 1;
	rd.MipLevels = 1;
	rd.SampleDesc.Count = 1;
	rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
	hr = ID3D12Device_CreateCommittedResource(dev->inner, &hp, D3D12_HEAP_FLAG_NONE, &rd,
						  D3D12_RESOURCE_STATE_GENERIC_READ, NULL, &IID_ID3D12Resource,
						  (void **)&answers);
	if (FAILED(hr))
		return umd12_ret("query answers buffer", hr);
	hr = ID3D12Resource_Map(answers, 0, NULL, (void **)&words);
	if (FAILED(hr)) {
		ID3D12Resource_Release(answers);
		return umd12_ret("query answers map", hr);
	}
	for (i = 0; i < per_region; i++) {
		words[REGION_OCCLUSION * per_region + i] = OCCLUSION_SAMPLES;
		words[REGION_BINARY * per_region + i] = 1;
		words[REGION_ZERO * per_region + i] = 0;
	}
	ID3D12Resource_Unmap(answers, 0, NULL);
	dev->query_answers = answers;
	return S_OK;
}

void umd12_query_destroy(UMD12_DEVICE *dev)
{
	if (dev->query_answers) {
		ID3D12Resource_Release(dev->query_answers);
		dev->query_answers = NULL;
	}
}

static UINT element_bytes(D3D12DDI_QUERY_TYPE type, UINT *region)
{
	*region = REGION_ZERO;
	switch (type) {
	case D3D12DDI_QUERY_TYPE_OCCLUSION:
		*region = REGION_OCCLUSION;
		return sizeof(UINT64);
	case D3D12DDI_QUERY_TYPE_BINARY_OCCLUSION:
		*region = REGION_BINARY;
		return sizeof(UINT64);
	case D3D12DDI_QUERY_TYPE_TIMESTAMP:
		return sizeof(UINT64);
	case D3D12DDI_QUERY_TYPE_PIPELINE_STATISTICS:
		return sizeof(D3D12_QUERY_DATA_PIPELINE_STATISTICS);
	case D3D12DDI_QUERY_TYPE_PIPELINE_STATISTICS1:
		return sizeof(D3D12_QUERY_DATA_PIPELINE_STATISTICS1);
	case D3D12DDI_QUERY_TYPE_SO_STATISTICS_STREAM0:
	case D3D12DDI_QUERY_TYPE_SO_STATISTICS_STREAM1:
	case D3D12DDI_QUERY_TYPE_SO_STATISTICS_STREAM2:
	case D3D12DDI_QUERY_TYPE_SO_STATISTICS_STREAM3:
		return sizeof(D3D12_QUERY_DATA_SO_STATISTICS);
	default:
		return 0;
	}
}

// Occlusion queries answer "visible" (many samples, binary 1) by default,
// the stand-in. RUXNUMD_OCCLUSION=real (or =raw) counts them through DXMT
// instead. This requires Winemetal to isolate the visibility region.
static BOOL count_occlusion(void)
{
	char value[16];
	DWORD n = GetEnvironmentVariableA("RUXNUMD_OCCLUSION", value, sizeof(value));

	return (n == 4 && !lstrcmpiA(value, "real")) || (n == 3 && !lstrcmpiA(value, "raw"));
}

// Select the backing store once. In particular a fixed visibility answer
// needs no DXMT visibility buffers, even for a large occlusion heap.
HRESULT umd12_query_heap_init(UMD12_DEVICE *dev, UMD12_QUERY_HEAP *qh, const D3D12_QUERY_HEAP_DESC *desc)
{
	BOOL hw;
	HRESULT hr;

	if (!desc->Count)
		return E_INVALIDARG;
	qh->count = desc->Count;
	switch (desc->Type) {
	case D3D12_QUERY_HEAP_TYPE_TIMESTAMP:
	case D3D12_QUERY_HEAP_TYPE_COPY_QUEUE_TIMESTAMP:
		hw = umd12_inner_timestamps() && qh->count <= MTL4_COUNTER_HEAP_MAX;
		umd_logf("umd12 timestamp queries: %s (count %u)",
			 UMD_S(hw ? "MTL4CounterHeap (DXMT)" : "CPU QPC (stand-in)"), (ULONG64)qh->count);
		if (!hw) {
			SIZE_T bytes = (SIZE_T)qh->count * sizeof(UINT64);

			if (bytes / sizeof(UINT64) != qh->count)
				return E_OUTOFMEMORY;
			qh->stamps = umd_alloc(bytes);
			return qh->stamps ? S_OK : E_OUTOFMEMORY;
		}
		break;
	case D3D12_QUERY_HEAP_TYPE_OCCLUSION:
		hw = count_occlusion();
		umd_logf("umd12 occlusion queries: %s", UMD_S(hw ? "counted (DXMT)" : "always visible (stand-in)"));
		break;
	case D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS:
	case D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS1:
	case D3D12_QUERY_HEAP_TYPE_SO_STATISTICS:
		hw = FALSE;
		break;
	default:
		return E_INVALIDARG;
	}
	if (hw)
		return ID3D12Device_CreateQueryHeap(dev->inner, desc, &IID_ID3D12QueryHeap, (void **)&qh->inner);

	umd12_lock(dev);
	hr = dev->query_answers ? S_OK : create_answers(dev);
	umd12_unlock(dev);
	return hr;
}

static void APIENTRY begin_query(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HQUERYHEAP hqh, D3D12DDI_QUERY_TYPE type,
				 UINT index)
{
	UMD12_COMMAND_LIST *cl = cl_of(hcl);
	UMD12_QUERY_HEAP *qh = hqh.pDrvPrivate;

	if (cl && cl->inner && qh && qh->inner &&
	    (type == D3D12DDI_QUERY_TYPE_OCCLUSION || type == D3D12DDI_QUERY_TYPE_BINARY_OCCLUSION))
		ID3D12GraphicsCommandList_BeginQuery(cl->inner, qh->inner, (D3D12_QUERY_TYPE)type, index);
}

static void APIENTRY end_query(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HQUERYHEAP hqh, D3D12DDI_QUERY_TYPE type,
			       UINT index)
{
	UMD12_QUERY_HEAP *qh = hqh.pDrvPrivate;
	LARGE_INTEGER now;

	if (!qh || index >= qh->count)
		return;
	if (cl_of(hcl) && cl_of(hcl)->inner && qh->inner) {
		ID3D12GraphicsCommandList_EndQuery(cl_of(hcl)->inner, qh->inner, (D3D12_QUERY_TYPE)type, index);
		return;
	}
	if (!qh->stamps)
		return;
	QueryPerformanceCounter(&now);
	qh->stamps[index] = (UINT64)now.QuadPart;
}

// Both command-list DDIs reset the same inner object. A recording has a
// single writer, so it can retain one successful query until destruction.
static ID3D12GraphicsCommandList2 *immediate_list(UMD12_COMMAND_LIST *cl)
{
	ID3D12GraphicsCommandList2 *list;

	if (cl->inner2)
		return cl->inner2;
	if (FAILED(ID3D12GraphicsCommandList_QueryInterface(cl->inner, &IID_ID3D12GraphicsCommandList2,
							    (void **)&list)))
		return NULL;
	cl->inner2 = list;
	return list;
}

// Timestamps: two 32-bit immediate writes per query, through DXMT's
// WriteBufferImmediate.
static void resolve_stamps(UMD12_COMMAND_LIST *cl, UMD12_QUERY_HEAP *qh, UINT start, UINT count,
			   UMD12_RESOURCE *dst, UINT64 offset)
{
	D3D12_WRITEBUFFERIMMEDIATE_PARAMETER params[64];
	ID3D12GraphicsCommandList2 *cl2 = immediate_list(cl);
	D3D12_GPU_VIRTUAL_ADDRESS va;

	if (!cl2) {
		umd_logf("umd12 FAIL ResolveQueryData: no WriteBufferImmediate for CPU timestamps");
		return;
	}
	va = ID3D12Resource_GetGPUVirtualAddress(dst->inner) + offset;
	while (count) {
		UINT i, n = count < ARRAYSIZE(params) / 2 ? count : ARRAYSIZE(params) / 2;

		for (i = 0; i < n; i++) {
			UINT64 v = qh->stamps[start + i];

			params[2 * i].Dest = va;
			params[2 * i].Value = (UINT)v;
			params[2 * i + 1].Dest = va + 4;
			params[2 * i + 1].Value = (UINT)(v >> 32);
			va += sizeof(UINT64);
		}
		ID3D12GraphicsCommandList2_WriteBufferImmediate(cl2, n * 2, params, NULL);
		start += n;
		count -= n;
	}
}

static void APIENTRY resolve_query(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HQUERYHEAP hqh, D3D12DDI_QUERY_TYPE type,
				   UINT start, UINT count, D3D12DDI_HRESOURCE hdst, UINT64 offset)
{
	UMD12_COMMAND_LIST *cl = cl_of(hcl);
	UMD12_QUERY_HEAP *qh = hqh.pDrvPrivate;
	UMD12_RESOURCE *dst = hdst.pDrvPrivate;
	UINT region, bytes = element_bytes(type, &region);
	UINT64 left;

	if (!cl || !cl->inner || !dst || !dst->inner || !qh || !count || start >= qh->count)
		return;
	if (count > qh->count - start)
		count = qh->count - start;
	if (!bytes) {
		umd_logf("umd12 ResolveQueryData: query type %u not answered", (ULONG64)type);
		return;
	}
	if (qh->inner) {
		ID3D12GraphicsCommandList_ResolveQueryData(cl->inner, qh->inner, (D3D12_QUERY_TYPE)type, start, count,
							   dst->inner, offset);
		return;
	}
	// Allocating a heap alone does not mean the application resolved
	// a query. Record the first use of each substitute answer separately.
	if (umd12_profile_on) {
		static volatile LONG seen;
		LONG bit = qh->stamps ? 1 : (2 << region);
		const char *kind = qh->stamps ? "cpu_timestamp" :
			region == REGION_OCCLUSION ? "occlusion" :
			region == REGION_BINARY ? "binary_occlusion" : "zero_statistics";

		if (!(seen & bit) && !(InterlockedOr(&seen, bit) & bit))
			umd_logf("umd12 fallback ResolveQueryData %s", UMD_S(kind));
	}
	if (qh->stamps) {
		resolve_stamps(cl, qh, start, count, dst, offset);
		return;
	}
	left = (UINT64)bytes * count;
	while (left) {
		UINT64 chunk = left < REGION_BYTES ? left : REGION_BYTES;

		ID3D12GraphicsCommandList_CopyBufferRegion(cl->inner, dst->inner, offset, cl->dev->query_answers,
							   (UINT64)region * REGION_BYTES, chunk);
		offset += chunk;
		left -= chunk;
	}
}

static void APIENTRY write_buffer_immediate(D3D12DDI_HCOMMANDLIST hcl, UINT count,
					    const D3D12DDI_WRITEBUFFERIMMEDIATE_PARAMETER_0032 *params,
					    const D3D12DDI_WRITEBUFFERIMMEDIATE_MODE_0032 *modes)
{
	UMD12_COMMAND_LIST *cl = cl_of(hcl);
	ID3D12GraphicsCommandList2 *cl2;

	_Static_assert(sizeof(D3D12DDI_WRITEBUFFERIMMEDIATE_PARAMETER_0032) ==
		       sizeof(D3D12_WRITEBUFFERIMMEDIATE_PARAMETER), "write-immediate layout");
	if (!cl || !cl->inner || !params)
		return;
	cl2 = immediate_list(cl);
	if (!cl2) {
		umd_logf("umd12 WriteBufferImmediate: inner list has no ID3D12GraphicsCommandList2");
		return;
	}
	ID3D12GraphicsCommandList2_WriteBufferImmediate(cl2, count,
							(const D3D12_WRITEBUFFERIMMEDIATE_PARAMETER *)params,
							(const D3D12_WRITEBUFFERIMMEDIATE_MODE *)modes);
}

static void APIENTRY resolve_region(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HRESOURCE hdst, UINT dst_sub,
				    UINT dst_x, UINT dst_y, D3D12DDI_HRESOURCE hsrc, UINT src_sub,
				    D3D12DDI_RECT *src_rect, DXGI_FORMAT format, D3D12DDI_RESOLVE_MODE mode)
{
	UMD12_COMMAND_LIST *cl = cl_of(hcl);
	UMD12_RESOURCE *dst = hdst.pDrvPrivate, *src = hsrc.pDrvPrivate;
	BOOL whole;

	if (!cl || !cl->inner || !dst || !dst->inner || !src || !src->inner)
		return;
	whole = !dst_x && !dst_y &&
		(!src_rect || (!src_rect->left && !src_rect->top && (UINT64)src_rect->right >= src->desc.Width &&
			       (UINT)src_rect->bottom >= src->desc.Height));
	if (whole && (mode == D3D12DDI_RESOLVE_MODE_AVERAGE || mode == D3D12DDI_RESOLVE_MODE_DECOMPRESS)) {
		ID3D12GraphicsCommandList_ResolveSubresource(cl->inner, dst->inner, dst_sub, src->inner, src_sub,
							     format);
		return;
	}
	umd_logf("umd12 ResolveSubresourceRegion: part of a subresource or mode %u, left out", (ULONG64)mode);
}

static void APIENTRY set_depth_bounds(D3D12DDI_HCOMMANDLIST hcl, FLOAT min, FLOAT max)
{
	UNREFERENCED_PARAMETER(hcl);
	UNREFERENCED_PARAMETER(min);
	UNREFERENCED_PARAMETER(max);
}

void umd12_fill_queries(D3D12DDI_COMMAND_LIST_FUNCS_3D_0022 *f)
{
	f->pfnBeginQuery = begin_query;
	f->pfnEndQuery = end_query;
	f->pfnResolveQueryData = resolve_query;
}

void umd12_fill_cmdlist_extras_0074(D3D12DDI_COMMAND_LIST_FUNCS_3D_0074 *f)
{
	f->pfnWriteBufferImmediate = write_buffer_immediate;
	f->pfnResourceResolveSubresourceRegion = resolve_region;
	f->pfnOMSetDepthBounds = set_depth_bounds;
}
