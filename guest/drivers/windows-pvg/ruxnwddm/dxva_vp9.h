// SPDX-License-Identifier: MIT
#ifndef RUXN_DXVA_VP9_H
#define RUXN_DXVA_VP9_H

#include "vdec_request.h"

// A short slice can count padding to the next 128-byte boundary. It
// hides a superframe index from the host. Require an exact partition
// before removing anything, since a plain tile can also end in zeros.
static uint32_t vp9_unpad(const uint8_t *bits, uint32_t len, uint8_t head)
{
	uint32_t end = len;
	while (end && len - end < 128 && !bits[end - 1]) --end;
	if (!end || end == len) return len;
	uint32_t mark = bits[end - 1], count = (mark & 7) + 1, bytes = ((mark >> 3) & 3) + 1;
	uint32_t index = 2 + count * bytes;
	if ((mark & 0xe0) != 0xc0 || end <= index || bits[end - index] != mark) return len;
	uint32_t left = end - index, at = left + 1;
	for (uint32_t i = 0; i < count; ++i) {
		uint32_t n = 0;
		for (uint32_t k = 0; k < bytes; ++k) n |= (uint32_t)bits[at++] << (8 * k);
		if (!n || n > left || (bits[end - index - left] & 0xf0) != head) return len;
		left -= n;
	}
	return left ? len : end;
}

static int dxva_vp9(const DXVA_PicParams_VP9 *p, const DXVA_Slice_VPx_Short *s,
		    const uint8_t *bits, uint32_t size, uint32_t w, uint32_t h,
		    int ten_bit, const uint8_t **unit, uint32_t *len)
{
	uint8_t profile = ten_bit ? 2u : 0u;
	uint8_t depth = ten_bit ? 2u : 0u;
	uint8_t head = ten_bit ? 0x90u : 0x80u;
	if (p->profile != profile || p->BitDepthMinus8Luma != depth || p->BitDepthMinus8Chroma != depth ||
	    !p->width || !p->height || p->width > w || p->height > h ||
	    s->wBadSliceChopping || !s->SliceBytesInBuffer || s->SliceBytesInBuffer > size ||
	    s->BSNALunitDataLocation > size - s->SliceBytesInBuffer ||
	    (bits[s->BSNALunitDataLocation] & 0xf0) != head)
		return 0;
	*unit = bits + s->BSNALunitDataLocation;
	*len = vp9_unpad(*unit, s->SliceBytesInBuffer, head);
	return 1;
}

#endif
