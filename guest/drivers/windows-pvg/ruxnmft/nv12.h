/* SPDX-License-Identifier: MIT */
#ifndef RUXNMFT_NV12_H
#define RUXNMFT_NV12_H

#include <stdint.h>
#include <string.h>

/* The wire pads only the chroma rows. Media Foundation uses one stride for both planes. */
static inline uint32_t nv12_stride(uint32_t w)
{
	return (w + 1) & ~1u;
}

static inline uint32_t nv12_sample_bytes(uint32_t w, uint32_t h)
{
	return nv12_stride(w) * (h + (h + 1) / 2);
}

static inline void nv12_copy(uint8_t *dst, const uint8_t *src, uint32_t w, uint32_t h, uint32_t bytes)
{
	if (w & 1u) {
		for (uint32_t y = 0; y < h; ++y) {
			memcpy(dst, src, w);
			dst[w] = 0;
			dst += w + 1;
			src += w;
		}
		bytes -= w * h;
	}
	memcpy(dst, src, bytes);
}

#endif
