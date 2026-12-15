// SPDX-License-Identifier: MIT
// On macOS: clang -O2 -Wall -Werror mac/vdec/tests/nv12.c -lcompression -o /tmp/nv12 && /tmp/nv12
#include <assert.h>
#include <compression.h>
#include <stdio.h>
#include <stdlib.h>
#include "../../../guest/drivers/windows-pvg/ruxnmft/nv12_lz4.h"

static void check(size_t bytes)
{
	uint8_t *input = malloc(bytes), *output = malloc(bytes), *block = malloc(bytes);
	assert(input && output && block);
	for (size_t i = 0; i < bytes; ++i)
		input[i] = i < bytes / 3 ? 0x80 : (uint8_t)(i + i / 1920);
	size_t n = compression_encode_buffer(block, bytes, input, bytes, NULL, COMPRESSION_LZ4_RAW);
	assert(n && n < bytes);
	assert(unpack_nv12(block, n, output, bytes));
	assert(!memcmp(input, output, bytes));
	assert(!unpack_nv12(block, n - 1, output, bytes));
	assert(!unpack_nv12(block, n, output, bytes - 1));
	printf("%zu bytes -> %zu bytes -> identical NV12\n", bytes, n);
	free(input);
	free(output);
	free(block);
}

int main(void)
{
	assert(!prefer_lz4(0, 3110400, 2000));
	assert(prefer_lz4(0, 3110400, 30000));
	assert(!prefer_lz4(0, 1500000, 9000));
	assert(prefer_lz4(1, 1500000, 9000));
	assert(!prefer_lz4(1, 1500000, 7000));
	assert(prefer_lz4(1, 1024, 1));
	check(1920 * 1080 * 3 / 2);
	check(3840 * 2160 * 3 / 2);
	// A repeated prefix with overlap, then five literals.
	uint8_t data[] = { 0x10, 'A', 1, 0, 0x50, 'B', 'C', 'D', 'E', 'F' };
	uint8_t out[10];
	assert(unpack_nv12(data, sizeof(data), out, sizeof(out)));
	assert(!memcmp(out, "AAAAABCDEF", 10));
	for (size_t n = 0; n < sizeof(data); ++n)
		assert(!unpack_nv12(data, n, out, sizeof(out)));
	data[2] = 0;
	assert(!unpack_nv12(data, sizeof(data), out, sizeof(out)));
	data[2] = 2;
	assert(!unpack_nv12(data, sizeof(data), out, sizeof(out)));
	data[0] = 0xf0;
	data[1] = 255;
	assert(!unpack_nv12(data, 2, out, sizeof(out)));
	return 0;
}
