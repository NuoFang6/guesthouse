// SPDX-License-Identifier: GPL-2.0-only OR MIT
//
// Memory for the device. The host reads guest memory by its physical
// address (it maps the guest's RAM as a whole and knows nothing of an
// IOMMU), so this memory comes straight from the memory manager, physically
// contiguous and aligned to the device's 16 KiB pages, not through a DMA
// adapter.

#include "ruxnwddm.h"

// The device's page numbers are 32-bit, so its memory must lie below this.
#define HIGHEST_DEVICE_ADDRESS	((1ULL << (32 + RUXNWDDM_PAGE_SHIFT)) - 1)

// Windows hands out 4 KiB pages and the device wants 16 KiB ones. Asking
// for one device page less a Windows page more than needed leaves room to
// move the start up to the next 16 KiB boundary.
NTSTATUS ruxnwddm_alloc_pages(RUXNWDDM_PAGES *block, SIZE_T bytes)
{
	SIZE_T slack = RUXNWDDM_PAGE_SIZE - PAGE_SIZE;
	PHYSICAL_ADDRESS lowest, highest, boundary, phys;
	ULONG64 aligned;
	PVOID allocation;

	lowest.QuadPart = 0;
	highest.QuadPart = (LONGLONG)HIGHEST_DEVICE_ADDRESS;
	boundary.QuadPart = 0;

	allocation = MmAllocateContiguousMemorySpecifyCache(bytes + slack, lowest, highest,
							    boundary, MmCached);
	if (!allocation)
		return STATUS_INSUFFICIENT_RESOURCES;

	phys = MmGetPhysicalAddress(allocation);
	aligned = ((ULONG64)phys.QuadPart + RUXNWDDM_PAGE_SIZE - 1) &
		  ~((ULONG64)RUXNWDDM_PAGE_SIZE - 1);

	block->allocation = allocation;
	block->va = (PUCHAR)allocation + (aligned - (ULONG64)phys.QuadPart);
	block->phys.QuadPart = (LONGLONG)aligned;
	block->bytes = bytes;
	RtlZeroMemory(block->va, bytes);
	return STATUS_SUCCESS;
}

void ruxnwddm_free_pages(RUXNWDDM_PAGES *block)
{
	if (block->allocation)
		MmFreeContiguousMemory(block->allocation);
	RtlZeroMemory(block, sizeof(*block));
}
