// SPDX-License-Identifier: MIT
//
// Metal heaps (MTLHeap) and the buffers and textures placed on them, for
// Direct3D 12's CreateHeap and CreatePlacedResource. They are Kosmodrom's
// (wm_kosm_res.c).

#include "wm_internal.h"

struct WMTSizeAndAlign MTLDevice_heapBufferSizeAndAlign(obj_handle_t dev, uint64_t length,
						       enum WMTResourceOptions options)
{
	CALLED();
	(void)dev;
	return wm_kosm_heap_buf_size_align(length, options);
}

struct WMTSizeAndAlign MTLDevice_heapTextureSizeAndAlign(obj_handle_t dev, struct WMTTextureInfo *info)
{
	CALLED();
	(void)dev;
	return wm_kosm_heap_tex_size_align(info);
}

obj_handle_t MTLDevice_newHeap(obj_handle_t dev, const struct WMTHeapInfo *info)
{
	obj_handle_t h;

	CALLED();
	(void)dev;
	if (!info)
		return 0;
	EnterCriticalSection(&lock);
	h = wm_kosm_new_heap(info);
	LeaveCriticalSection(&lock);
	return h;
}

obj_handle_t MTLHeap_newBuffer(obj_handle_t heap_h, struct WMTBufferInfo *info, uint64_t offset)
{
	obj_handle_t h;

	CALLED();
	if (!info)
		return 0;
	EnterCriticalSection(&lock);
	h = wm_kosm_heap_new_buffer(heap_h, info, offset);
	LeaveCriticalSection(&lock);
	return h;
}

obj_handle_t MTLHeap_newTexture(obj_handle_t heap_h, struct WMTTextureInfo *info, uint64_t offset)
{
	obj_handle_t h;

	CALLED();
	if (!info)
		return 0;
	EnterCriticalSection(&lock);
	h = wm_kosm_heap_new_texture(heap_h, info, offset);
	LeaveCriticalSection(&lock);
	return h;
}
