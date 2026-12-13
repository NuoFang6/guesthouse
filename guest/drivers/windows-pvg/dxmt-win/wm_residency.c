// SPDX-License-Identifier: MIT
//
// Residency sets (MTLResidencySet), which DXMT makes for Direct3D 12's
// descriptor heaps. Kosmodrom's resources stay resident from when they are
// made, so a set is a handle and nothing more: what is added to it, and the
// queue it is attached to, change nothing.

#include "wm_internal.h"

obj_handle_t MTLDevice_newResidencySet(obj_handle_t dev, uint64_t init_capacity, obj_handle_t *err_out)
{
	obj_handle_t h;

	CALLED();
	(void)dev;
	(void)init_capacity;
	if (err_out)
		*err_out = 0;
	EnterCriticalSection(&lock);
	h = new_object(K_RESIDENCY_SET);
	LeaveCriticalSection(&lock);
	return h;
}

void MTLResidencySet_addAllocations(obj_handle_t residency_set, const obj_handle_t *allocations, uint64_t count)
{
	CALLED();
	(void)residency_set;
	(void)allocations;
	(void)count;
}

void MTLResidencySet_removeAllocations(obj_handle_t residency_set, const obj_handle_t *allocations, uint64_t count)
{
	CALLED();
	(void)residency_set;
	(void)allocations;
	(void)count;
}

void MTLResidencySet_removeAllAllocations(obj_handle_t residency_set)
{
	CALLED();
	(void)residency_set;
}

void MTLResidencySet_commit(obj_handle_t residency_set)
{
	CALLED();
	(void)residency_set;
}

void MTLCommandQueue_addResidencySet(obj_handle_t queue, obj_handle_t residency_set)
{
	CALLED();
	(void)queue;
	(void)residency_set;
}
