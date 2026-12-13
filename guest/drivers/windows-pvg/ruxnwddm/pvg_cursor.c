// SPDX-License-Identifier: GPL-2.0-only OR MIT
//
// The pointer. Windows hands its picture and its place to
// DxgkDdiSetPointerShape and DxgkDdiSetPointerPosition; they are kept here,
// the picture as 32-bit pixels with alpha, and marked dirty. The flip worker
// sends what is dirty to the display (kosm_display_flush_cursor in
// pvg_kosm_display.c), so nothing here waits or touches the device.

#include "pvg.h"

// The largest picture the driver says it takes (caps.c).
#define CURSOR_MAX_SIDE		256
#define GLYPH_BYTES		(CURSOR_MAX_SIDE * CURSOR_MAX_SIDE * 4)
#define POOL_TAG_CURSOR		'dxur'

void pvg_cursor_init(RUXNWDDM_PVG *pvg)
{
	KeInitializeSpinLock(&pvg->cursor.lock);
	pvg->cursor.staging = ExAllocatePool2(POOL_FLAG_NON_PAGED, GLYPH_BYTES, POOL_TAG_CURSOR);
}

void pvg_cursor_free(RUXNWDDM_PVG *pvg)
{
	if (pvg->cursor.staging) {
		ExFreePoolWithTag(pvg->cursor.staging, POOL_TAG_CURSOR);
		pvg->cursor.staging = NULL;
	}
}

static void convert_pixels(const DXGKARG_SETPOINTERSHAPE *args, ULONG *dst)
{
	const UCHAR *src = args->pPixels;
	ULONG w = args->Width, h = args->Height, pitch = args->Pitch;
	ULONG y, x;

	if (args->Flags.Monochrome) {
		const UCHAR *and_plane = src;
		const UCHAR *xor_plane = src + (SIZE_T)h * pitch;

		for (y = 0; y < h; y++) {
			const UCHAR *ar = and_plane + (SIZE_T)y * pitch;
			const UCHAR *xr = xor_plane + (SIZE_T)y * pitch;

			for (x = 0; x < w; x++) {
				UCHAR mask = (UCHAR)(0x80u >> (x & 7u));
				BOOLEAN a_bit = (ar[x >> 3] & mask) != 0;
				BOOLEAN x_bit = (xr[x >> 3] & mask) != 0;
				ULONG px;

				if (!a_bit)
					px = x_bit ? 0xffffffffu : 0xff000000u;
				else
					px = x_bit ? 0xff000000u : 0x00000000u;
				dst[y * w + x] = px;
			}
		}
		return;
	}

	for (y = 0; y < h; y++) {
		const ULONG *row = (const ULONG *)(src + (SIZE_T)y * pitch);

		for (x = 0; x < w; x++) {
			ULONG px = row[x], out;

			if (args->Flags.MaskedColor) {
				ULONG alpha = px >> 24;
				ULONG rgb = px & 0x00ffffffu;

				out = (alpha == 0x00u || rgb != 0u) ? (0xff000000u | rgb) : 0u;
			} else {
				ULONG a = px >> 24;
				ULONG r = (((px >> 16) & 0xffu) * a + 127u) / 255u;
				ULONG g = (((px >> 8) & 0xffu) * a + 127u) / 255u;
				ULONG b = ((px & 0xffu) * a + 127u) / 255u;

				out = (a << 24) | (r << 16) | (g << 8) | b;
			}
			dst[y * w + x] = out;
		}
	}
}

NTSTATUS pvg_cursor_set_shape(RUXNWDDM_PVG *pvg, const DXGKARG_SETPOINTERSHAPE *args)
{
	struct pvg_cursor *cursor = &pvg->cursor;
	ULONG w, h, row_min, bytes;
	ULONG *scratch;
	KIRQL irql;

	if (args->VidPnSourceId != RUXNWDDM_SOURCE_ID || !args->pPixels ||
	    !args->Width || !args->Height ||
	    args->Width > CURSOR_MAX_SIDE || args->Height > CURSOR_MAX_SIDE ||
	    args->XHot >= args->Width || args->YHot >= args->Height)
		return STATUS_INVALID_PARAMETER;
	if (!args->Flags.Color && !args->Flags.Monochrome && !args->Flags.MaskedColor)
		return STATUS_NOT_SUPPORTED;

	w = args->Width;
	h = args->Height;
	row_min = args->Flags.Monochrome ? ((w + 7u) / 8u) : (w * 4u);
	if (args->Pitch < row_min)
		return STATUS_INVALID_PARAMETER;

	bytes = w * h * 4u;
	scratch = ExAllocatePool2(POOL_FLAG_NON_PAGED, bytes, POOL_TAG_CURSOR);
	if (!scratch)
		return STATUS_INSUFFICIENT_RESOURCES;
	convert_pixels(args, scratch);

	KeAcquireSpinLock(&cursor->lock, &irql);
	if (cursor->staging)
		RtlCopyMemory(cursor->staging, scratch, bytes);
	cursor->w = w;
	cursor->h = h;
	cursor->hot_x = args->XHot;
	cursor->hot_y = args->YHot;
	cursor->glyph_dirty = cursor->staging != NULL;
	KeReleaseSpinLock(&cursor->lock, irql);

	ExFreePoolWithTag(scratch, POOL_TAG_CURSOR);
	if (pvg->adapter->flip.running)
		KeSetEvent(&pvg->adapter->flip.copy_wake, IO_NO_INCREMENT, FALSE);
	return STATUS_SUCCESS;
}

NTSTATUS pvg_cursor_set_position(RUXNWDDM_PVG *pvg, const DXGKARG_SETPOINTERPOSITION *args)
{
	struct pvg_cursor *cursor = &pvg->cursor;
	BOOLEAN visible;
	KIRQL irql;

	if (args->VidPnSourceId != RUXNWDDM_SOURCE_ID)
		return STATUS_INVALID_PARAMETER;
	visible = args->Flags.Visible != 0;

	KeAcquireSpinLock(&cursor->lock, &irql);
	if (cursor->visible != visible)
		cursor->show_dirty = TRUE;
	cursor->visible = visible;
	if (visible) {
		cursor->x = args->X;
		cursor->y = args->Y;
	}
	cursor->pos_dirty = TRUE;
	KeReleaseSpinLock(&cursor->lock, irql);

	if (pvg->adapter->flip.running)
		KeSetEvent(&pvg->adapter->flip.copy_wake, IO_NO_INCREMENT, FALSE);
	return STATUS_SUCCESS;
}
