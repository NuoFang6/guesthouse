// SPDX-License-Identifier: MIT
// One independent raw LZ4 block, with the exact output length known from NV12 geometry.
#ifndef RUXN_NV12_LZ4_H
#define RUXN_NV12_LZ4_H
#include <stdint.h>
#include <string.h>

// Begin with raw frames. On a fast path LZ4 takes longer than the reads it saves.
// At 1080p the codec pair costs about 8 ms to save roughly half a frame, so
// switch on below 150 MB/s and back off above 200 MB/s. Ignore tiny samples.
static inline int prefer_lz4(int enabled, size_t bytes, uint64_t usec)
{
	if (bytes < 65536) return enabled;
	return bytes < usec * (enabled ? 200 : 150);
}

static int block_length(const uint8_t **src, const uint8_t *end, size_t *n)
{
	if (*n == 15) {
		uint8_t b;
		do {
			if (*src == end || *n > SIZE_MAX - 255) return 0;
			b = *(*src)++;
			*n += b;
		} while (b == 255);
	}
	return 1;
}

static int unpack_nv12(const uint8_t *src, size_t bytes, uint8_t *dst, size_t size)
{
	const uint8_t *end = src + bytes;
	uint8_t *out = dst, *limit = dst + size;
	while (src < end) {
		unsigned token = *src++;
		size_t n = token >> 4;
		if (!block_length(&src, end, &n) || n > (size_t)(end - src) || n > (size_t)(limit - out))
			return 0;
		memcpy(out, src, n);
		src += n;
		out += n;
		if (src == end) return out == limit;
		if (end - src < 2) return 0;
		size_t offset = src[0] | ((size_t)src[1] << 8);
		src += 2;
		n = token & 15;
		if (!offset || offset > (size_t)(out - dst) || !block_length(&src, end, &n) ||
		    limit - out < 4 || n > (size_t)(limit - out) - 4)
			return 0;
		n += 4;
		// Copy from the start of the match, doubling the available prefix on overlap.
		const uint8_t *match = out - offset;
		while (n > offset) {
			memcpy(out, match, offset);
			out += offset;
			n -= offset;
			offset *= 2;
		}
		memcpy(out, match, n);
		out += n;
	}
	return 0;
}
#endif
