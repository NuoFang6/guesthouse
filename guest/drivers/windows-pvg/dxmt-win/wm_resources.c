// SPDX-License-Identifier: MIT
//
// winemetal's buffers and textures, which are Kosmodrom's (wm_kosm_res.c).
// The views of textures are wm_views.c's.

#include "wm_internal.h"

// ---------------------------------------------------------------------
// Buffers and textures.

// RuxnVisibilityBufferNext: the calling thread's next newBuffer is a
// visibility result buffer (wm_kosm_res.c).
static _Thread_local bool visibility_next;

__declspec(dllexport) void WINAPI RuxnVisibilityBufferNext(void)
{
	visibility_next = true;
}

obj_handle_t MTLDevice_newBuffer(obj_handle_t dev, struct WMTBufferInfo *info)
{
	obj_handle_t h;
	bool alone;

	CALLED();
	(void)dev;
	EnterCriticalSection(&lock);
	alone = visibility_next;
	visibility_next = false;
	h = wm_kosm_new_buffer(info, alone);
	LeaveCriticalSection(&lock);
	return h;
}

void MTLBuffer_didModifyRange(obj_handle_t buffer, uint64_t start, uint64_t length)
{
	CALLED();
	(void)start;
	(void)length;
	EnterCriticalSection(&lock);
	wm_kosm_buffer_did_modify(buffer);
	LeaveCriticalSection(&lock);
}

void MTLBuffer_updateContents(obj_handle_t buffer, uint64_t offset, struct WMTConstMemoryPointer data,
			      uint64_t length)
{
	CALLED();
	EnterCriticalSection(&lock);
	wm_kosm_buffer_update_contents(buffer, offset, data, length);
	LeaveCriticalSection(&lock);
}

// A format as the device is told it: without DXMT's custom-swizzle bits,
// and, where a pipeline names its depth and stencil attachments, Metal's
// Depth32Float_Stencil8 (which DXMT makes for D24S8 and D32S8) as its two
// halves.
uint32_t wm_base_format(uint32_t format)
{
	/* Strip DXMT custom-swizzle bits (0xfff000) above the base Metal format. */
	return (format & 0xff000000u) == 0 ? (format & 0xfffu) : format;
}

uint32_t wm_depth_format(uint32_t format)
{
	return format == WMTPixelFormatDepth32Float_Stencil8 ? WMTPixelFormatDepth32Float : format;
}

uint32_t wm_stencil_format(uint32_t format)
{
	return format == WMTPixelFormatDepth32Float_Stencil8 ? WMTPixelFormatStencil8 : format;
}

obj_handle_t MTLDevice_newTexture(obj_handle_t dev, struct WMTTextureInfo *info)
{
	obj_handle_t h;

	CALLED();
	(void)dev;
	EnterCriticalSection(&lock);
	h = wm_kosm_new_texture(info);
	LeaveCriticalSection(&lock);
	return h;
}

obj_handle_t MTLBuffer_newTexture(obj_handle_t buffer, struct WMTTextureInfo *info, uint64_t offset,
				  uint64_t bytes_per_row)
{
	obj_handle_t h;

	CALLED();
	EnterCriticalSection(&lock);
	h = wm_kosm_buffer_new_texture(buffer, info, offset, bytes_per_row);
	LeaveCriticalSection(&lock);
	return h;
}

void MTLTexture_replaceRegion(obj_handle_t texture, struct WMTOrigin origin, struct WMTSize size, uint64_t level,
			      uint64_t slice, struct WMTMemoryPointer data, uint64_t bytes_per_row,
			      uint64_t bytes_per_image)
{
	CALLED();
	EnterCriticalSection(&lock);
	wm_kosm_texture_cpu_copy(texture, origin, size, level, slice, data, bytes_per_row,
				 bytes_per_image, true);
	LeaveCriticalSection(&lock);
}

void MTLTexture_getBytes(obj_handle_t texture, struct WMTOrigin origin, struct WMTSize size, uint64_t level,
			 uint64_t slice, struct WMTMemoryPointer data, uint64_t bytes_per_row,
			 uint64_t bytes_per_image)
{
	CALLED();
	EnterCriticalSection(&lock);
	wm_kosm_texture_cpu_copy(texture, origin, size, level, slice, data, bytes_per_row,
				 bytes_per_image, false);
	LeaveCriticalSection(&lock);
}
