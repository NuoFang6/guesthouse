// SPDX-License-Identifier: MIT
//
// The views of textures, which are Kosmodrom's (wm_kosm_res.c), and what
// DXMT asks of a texture.

#include "wm_internal.h"

obj_handle_t MTLTexture_newTextureView(obj_handle_t texture, enum WMTPixelFormat format,
				       enum WMTTextureType texture_type, uint16_t level_start, uint16_t level_count,
				       uint16_t slice_start, uint16_t slice_count,
				       struct WMTTextureSwizzleChannels swizzle, uint64_t *out_gpu_resource_id)
{
	obj_handle_t h;

	CALLED();
	EnterCriticalSection(&lock);
	h = wm_kosm_new_texture_view(texture, format, texture_type, level_start,
				     level_count, slice_start, slice_count, swizzle,
				     out_gpu_resource_id);
	LeaveCriticalSection(&lock);
	return h;
}

static struct WMTTextureInfo *texture_info(obj_handle_t texture)
{
	struct object *t = get(texture, K_TEXTURE);

	return t ? &t->u.kosm.tex_info : NULL;
}

enum WMTPixelFormat MTLTexture_pixelFormat(obj_handle_t texture)
{
	struct WMTTextureInfo *i = texture_info(texture);

	CALLED();
	return i ? i->pixel_format : WMTPixelFormatInvalid;
}

uint64_t MTLTexture_width(obj_handle_t texture)
{
	struct WMTTextureInfo *i = texture_info(texture);

	CALLED();
	return i ? i->width : 0;
}

uint64_t MTLTexture_height(obj_handle_t texture)
{
	struct WMTTextureInfo *i = texture_info(texture);

	CALLED();
	return i ? i->height : 0;
}

// Depth and array length as Metal answers them: a 3D texture's depth, an
// array's elements (a cube is one).
uint64_t MTLTexture_depth(obj_handle_t texture)
{
	struct WMTTextureInfo *i = texture_info(texture);

	CALLED();
	return i ? (i->type == WMTTextureType3D && i->depth ? i->depth : 1) : 0;
}

uint64_t MTLTexture_arrayLength(obj_handle_t texture)
{
	struct WMTTextureInfo *i = texture_info(texture);

	CALLED();
	return i ? (i->array_length ? i->array_length : 1) : 0;
}

// The levels the device has of it.
uint64_t MTLTexture_mipmapLevelCount(obj_handle_t texture)
{
	struct object *t = get(texture, K_TEXTURE);

	CALLED();
	return t ? t->u.kosm.tex_levels : 0;
}
