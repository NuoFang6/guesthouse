// SPDX-License-Identifier: MIT
//
// Raw facts of every CreateHeapAndResource call and of the size query
// before it, under RUXNUMD_LOG: which argument pointers are NULL, the
// handle values the runtime hands over, and every field that could carry a
// heap or an offset, so one run shows how the runtime names a placed
// resource's heap. Resource creation, not a frame path.

#include "umd12.h"

void umd12_log_heap_res_sizes(const D3D12DDIARG_CREATEHEAP_0001 *heap_args,
			      const D3D12DDIARG_CREATERESOURCE_0003 *res_args,
			      D3D12DDI_HEAP_AND_RESOURCE_SIZES sizes)
{
	if (!umd_log_on() || (umd12_timeline_on && !heap_args && res_args &&
			      res_args->ResourceType == D3D12DDI_RT_BUFFER))
		return;
	umd_logf("umd12 raw CalcHeapAndResourceSizes heap args %X res args %X -> heap %u resource %u",
		 (ULONG64)(ULONG_PTR)heap_args, (ULONG64)(ULONG_PTR)res_args, (ULONG64)sizes.Heap,
		 (ULONG64)sizes.Resource);
}

static void log_heap_args(const D3D12DDIARG_CREATEHEAP_0001 *a)
{
	umd_logf("umd12 raw   heap args: bytes %X alignment %X pool %u cpu page %u flags %x "
		 "creation mask %x visible mask %x",
		 (ULONG64)a->ByteSize, (ULONG64)a->Alignment, (ULONG64)a->MemoryPool,
		 (ULONG64)a->CPUPageProperty, (ULONG64)a->Flags, (ULONG64)a->CreationNodeMask,
		 (ULONG64)a->VisibleNodeMask);
}

static void log_res_args(const D3D12DDIARG_CREATERESOURCE_0003 *a)
{
	const void *base = a->ReuseBufferGPUVA.BaseAddress.UMD.hResource.pDrvPrivate;

	umd_logf("umd12 raw   res args: reuse hResource %X offset %X type %u width %X height %u "
		 "depth/array %u mips %u format %u samples %u/%u layout %u flags %x state %x row major %X",
		 (ULONG64)(ULONG_PTR)base, (ULONG64)a->ReuseBufferGPUVA.BaseAddress.UMD.Offset,
		 (ULONG64)a->ResourceType, (ULONG64)a->Width, (ULONG64)a->Height,
		 (ULONG64)a->DepthOrArraySize, (ULONG64)a->MipLevels, (ULONG64)a->Format,
		 (ULONG64)a->SampleDesc.Count, (ULONG64)a->SampleDesc.Quality, (ULONG64)a->Layout,
		 (ULONG64)a->Flags, (ULONG64)a->InitialResourceState,
		 (ULONG64)(ULONG_PTR)a->pRowMajorLayout);
	// What the reuse handle points at, read as our resource would be
	// (inner, heap, runtime handle, then the description); the placement
	// lookup reads the same memory already.
	if (base) {
		const ULONG64 *q = base;

		umd_logf("umd12 raw   at hResource: %X %X %X %X", q[0], q[1], q[2], q[3]);
	}
}

void umd12_log_heap_res_call(const D3D12DDIARG_CREATEHEAP_0001 *heap_args, D3D12DDI_HHEAP hheap,
			     D3D12DDI_HRTRESOURCE hrt, const D3D12DDIARG_CREATERESOURCE_0003 *res_args,
			     D3D12DDI_HRESOURCE hres)
{
	if (!umd_log_on() || (umd12_timeline_on && !heap_args && res_args &&
			      res_args->ResourceType == D3D12DDI_RT_BUFFER))
		return;
	umd_logf("umd12 raw CreateHeapAndResource heap args %X hheap %X hrt %X res args %X hres %X",
		 (ULONG64)(ULONG_PTR)heap_args, (ULONG64)(ULONG_PTR)hheap.pDrvPrivate,
		 (ULONG64)(ULONG_PTR)hrt.handle, (ULONG64)(ULONG_PTR)res_args,
		 (ULONG64)(ULONG_PTR)hres.pDrvPrivate);
	if (heap_args)
		log_heap_args(heap_args);
	if (res_args)
		log_res_args(res_args);
}

void umd12_log_heap_res_result(const UMD12_HEAP *heap, const UMD12_RESOURCE *r,
			       const UMD12_HEAP *placement, HRESULT hr)
{
	// What was made: a resource in a heap of its own with an inner heap
	// (a buffer 64 KiB wide or a multiple), committed (a texture, or a
	// buffer of another width: heap inner 0 is right then), or placed or
	// reserved (no heap argument, so heap inner reads 0).
	const char *made = !heap ? "placed or reserved" : heap->inner ? "in a heap of its own" : "committed";
	// A buffer's GPU address as CheckResourceVirtualAddress gives it: the
	// runtime may hold it to the placement alignments (64 KiB, the heap's).
	ULONG64 va = 0;

	if (umd12_timeline_on && !heap && SUCCEEDED(hr) && r && r->inner &&
	    r->desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER)
		return;
	if (SUCCEEDED(hr) && r && r->inner && r->desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER)
		va = ID3D12Resource_GetGPUVirtualAddress(r->inner);
	umd_logf("umd12 raw   -> hr=%x %s: heap inner %X heap's committed %X resource inner %X "
		 "resource heap %X placement %X (inner %X) va %X",
		 (ULONG64)(ULONG)hr, UMD_S(made), (ULONG64)(ULONG_PTR)(heap ? heap->inner : NULL),
		 (ULONG64)(ULONG_PTR)(heap ? heap->committed_res : NULL),
		 (ULONG64)(ULONG_PTR)(r ? r->inner : NULL), (ULONG64)(ULONG_PTR)(r ? r->heap : NULL),
		 (ULONG64)(ULONG_PTR)placement,
		 (ULONG64)(ULONG_PTR)(placement ? placement->inner : NULL), va);
}
