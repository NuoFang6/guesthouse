// SPDX-License-Identifier: GPL-2.0-only OR MIT
//
// The firmware's framebuffer under the driver's hands: blanked when no
// source is on, and the bugcheck screen (system display), which the device
// is told to show again and which is written at high IRQL with nothing
// else running. No frame goes this way.

#include "ruxnwddm.h"

// Copies one rectangle of the picture to the same place in the framebuffer,
// clipped to both.
static void copy_rect(RUXNWDDM_ADAPTER *a, const UCHAR *source, ULONG source_pitch,
			 const RECT *rect)
{
	RUXNWDDM_SCANOUT *s = &a->scanout;
	LONG left = max(rect->left, 0), top = max(rect->top, 0);
	LONG right = min(rect->right, (LONG)s->width), bottom = min(rect->bottom, (LONG)s->height);
	SIZE_T row_bytes;
	LONG y;

	if (right <= left || bottom <= top)
		return;
	row_bytes = (SIZE_T)(right - left) * RUXNWDDM_BYTES_PER_PIXEL;
	for (y = top; y < bottom; y++) {
		const UCHAR *from = source + (SIZE_T)y * source_pitch +
				    (SIZE_T)left * RUXNWDDM_BYTES_PER_PIXEL;
		UCHAR *to = s->va + (SIZE_T)y * s->pitch + (SIZE_T)left * RUXNWDDM_BYTES_PER_PIXEL;

		RtlCopyMemory(to, from, row_bytes);
	}
}

void ruxnwddm_blank(RUXNWDDM_ADAPTER *a)
{
	RUXNWDDM_SCANOUT *s = &a->scanout;
	ULONG y;

	if (!s->va)
		return;
	for (y = 0; y < s->height; y++)
		RtlZeroMemory(s->va + (SIZE_T)y * s->pitch, (SIZE_T)s->width * RUXNWDDM_BYTES_PER_PIXEL);
}

// The bugcheck screen. The framebuffer is already mapped; the device is
// told to show it again, and it is cleared.
NTSTATUS ruxnwddm_system_display_enable(RUXNWDDM_ADAPTER *a, UINT *width, UINT *height,
					D3DDDIFORMAT *format)
{
	if (!a->scanout.va || !ruxnwddm_show_boot_frame(a))
		return STATUS_UNSUCCESSFUL;
	*width = a->scanout.width;
	*height = a->scanout.height;
	*format = D3DDDIFMT_X8R8G8B8;
	ruxnwddm_blank(a);
	return STATUS_SUCCESS;
}

void ruxnwddm_system_display_write(RUXNWDDM_ADAPTER *a, const VOID *source, UINT width,
				   UINT height, UINT stride, UINT x, UINT y)
{
	RECT rect;
	const UCHAR *origin;

	if (!a->scanout.va || x >= a->scanout.width || y >= a->scanout.height)
		return;
	// copy_rect reads the source at the destination's coordinates, so the
	// block's origin is moved back by (x, y).
	origin = (const UCHAR *)source - (SSIZE_T)y * stride - (SSIZE_T)x * RUXNWDDM_BYTES_PER_PIXEL;
	rect.left = (LONG)x;
	rect.top = (LONG)y;
	rect.right = (LONG)(x + width);
	rect.bottom = (LONG)(y + height);
	copy_rect(a, origin, stride, &rect);
}
