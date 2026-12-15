// SPDX-License-Identifier: MIT
//
// Residency of the allocations ruxnumd.dll makes. Under WDDM 2 an
// allocation is not resident when it is made, and the graphics kernel
// refuses a present or a flip that names one that nobody asked to be
// resident; the runtime asks only for the allocations it makes itself, not
// for those AllocateCb hands back to the driver. So every allocation of
// ours is asked for once, on a paging queue of the device's own, and the
// request lasts as long as the allocation. Triton does the same
// (tritonKm.c, MIT, Copyright Turing Software LLC: its notes say why); the
// code is ours.

#include "umd.h"

// How long a queued request is waited for, at most.
#define RESIDENT_WAIT_MS	5000

static BOOL paging_queue(UMD_DEVICE *dev)
{
	D3DDDICB_CREATEPAGINGQUEUE pq;

	if (dev->paging_queue)
		return TRUE;
	if (dev->paging_queue_failed || !dev->kt->pfnCreatePagingQueueCb || !dev->kt->pfnMakeResidentCb)
		return FALSE;
	umd_zero(&pq, sizeof(pq));
	pq.Priority = D3DDDI_PAGINGQUEUE_PRIORITY_NORMAL;
	if (FAILED(dev->kt->pfnCreatePagingQueueCb(dev->runtime.handle, &pq)) || !pq.hPagingQueue) {
		dev->paging_queue_failed = TRUE;
		umd_log("CreatePagingQueue failed", 0);
		return FALSE;
	}
	dev->paging_queue = pq.hPagingQueue;
	dev->paging_fence = pq.FenceValueCPUVirtualAddress;
	return TRUE;
}

void umd_make_resident(UMD_DEVICE *dev, D3DKMT_HANDLE allocation)
{
	D3DDDI_MAKERESIDENT mr;
	ULONGLONG deadline;
	HRESULT hr;

	if (!allocation || !paging_queue(dev))
		return;
	umd_zero(&mr, sizeof(mr));
	mr.hPagingQueue = dev->paging_queue;
	mr.NumAllocations = 1;
	mr.AllocationList = &allocation;
	hr = dev->kt->pfnMakeResidentCb(dev->runtime.handle, &mr);
	if (hr == E_PENDING && dev->paging_fence) {
		// Queued: done once the paging fence reaches the value given.
		deadline = GetTickCount64() + RESIDENT_WAIT_MS;
		while (*(volatile const UINT64 *)dev->paging_fence < mr.PagingFenceValue &&
		       GetTickCount64() < deadline)
			Sleep(0);
	} else if (FAILED(hr)) {
		umd_log("MakeResident failed", (ULONG)hr);
	}
}

static HRESULT trim_residency(DXGI_DDI_ARG_TRIMRESIDENCYSET *args, BOOL d3d12)
{
	UINT dropped;

	if (!args || !args->hDevice || args->TrimFlags.Reserved ||
	    (args->TrimFlags.PeriodicTrim && args->TrimFlags.RestartPeriodicTrim))
		return E_INVALIDARG;
	if (d3d12)
		dropped = umd12_blt_trim((struct umd12_device *)args->hDevice, args);
	else
		dropped = umd_blt_trim((UMD_DEVICE *)args->hDevice, args);
	umd_logf("DXGI TrimResidencySet D3D%u flags %x budget bytes %X cache entries released %u",
		 (ULONG64)(d3d12 ? 12 : 11), (ULONG64)args->TrimFlags.Value,
		 args->TrimFlags.TrimToBudget ? args->NumBytesToTrim : 0, (ULONG64)dropped);
	return S_OK;
}

HRESULT APIENTRY umd_trim_residency(DXGI_DDI_ARG_TRIMRESIDENCYSET *args)
{
	return trim_residency(args, FALSE);
}

HRESULT APIENTRY umd12_trim_residency(DXGI_DDI_ARG_TRIMRESIDENCYSET *args)
{
	return trim_residency(args, TRUE);
}
