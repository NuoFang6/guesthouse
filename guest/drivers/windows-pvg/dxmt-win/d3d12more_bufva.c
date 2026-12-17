// SPDX-License-Identifier: MIT
//
// d3d12more's bufva test (see d3d12more.c for the program): the GPU
// addresses of buffers, as Direct3D 12 defines them and engines rely on.
//   - committed buffers of odd sizes (1, 100, 4096, 65537 bytes, 3 MiB + 5)
//     in default and upload heaps: each address a multiple of 64 KiB;
//   - heaps of 64 KiB and 4 MiB alignment, buffers placed at several
//     offsets: each address a multiple of 64 KiB, the one at offset 0 of
//     the 4 MiB-aligned heap a multiple of 4 MiB, and each address the
//     address at offset 0 plus its offset.
// Driver 0.3.141.0 handed out addresses only 32 KiB apart; an engine took a
// heap offset of 32768 from one, which the runtime refused (r141).

#include "d3d12more.h"

#define KIB 1024ull
#define MIB (1024ull * KIB)

static int check(const char *what, D3D12_GPU_VIRTUAL_ADDRESS va, UINT64 align)
{
	int bad = va % align != 0;

	printf("bufva %s: 0x%llx, %s of %llu\n", what, (unsigned long long)va, bad ? "NOT a multiple" : "a multiple",
	       (unsigned long long)align);
	return bad;
}

static int committed(struct ctx *c)
{
	static const UINT64 sizes[] = { 1, 100, 4096, 65537, 3 * MIB + 5 };
	const D3D12_HEAP_PROPERTIES *heaps[2] = { &util_default_heap, &util_upload_heap };
	UINT h, i, failed = 0;

	for (h = 0; h < 2; h++)
		for (i = 0; i < ARRAYSIZE(sizes); i++) {
			ID3D12Resource *b;
			char what[80];

			if (util_buffer(c, heaps[h], sizes[i], D3D12_RESOURCE_FLAG_NONE,
					h ? D3D12_RESOURCE_STATE_GENERIC_READ : D3D12_RESOURCE_STATE_COMMON, &b)) {
				printf("bufva committed %llu bytes: not made\n", (unsigned long long)sizes[i]);
				failed++;
				continue;
			}
			snprintf(what, sizeof(what), "committed %s buffer of %llu bytes", h ? "upload" : "default",
				 (unsigned long long)sizes[i]);
			failed += check(what, ID3D12Resource_GetGPUVirtualAddress(b), 64 * KIB);
			ID3D12Resource_Release(b);
		}
	return failed;
}

static int placed(struct ctx *c, UINT64 heap_align)
{
	static const UINT64 offsets[] = { 0, 64 * KIB, 192 * KIB, 4 * MIB, 5 * MIB + 64 * KIB };
	D3D12_HEAP_DESC hd = { 16 * MIB, util_default_heap, heap_align, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS };
	D3D12_GPU_VIRTUAL_ADDRESS base = 0;
	ID3D12Heap *heap;
	UINT i, failed = 0;
	HRESULT hr;

	hr = ID3D12Device_CreateHeap(c->dev, &hd, &IID_ID3D12Heap, (void **)&heap);
	if (FAILED(hr)) {
		printf("bufva heap of %llu alignment: %08lx\n", (unsigned long long)heap_align, (unsigned long)hr);
		return 1;
	}
	for (i = 0; i < ARRAYSIZE(offsets); i++) {
		D3D12_RESOURCE_DESC rd;
		ID3D12Resource *b;
		D3D12_GPU_VIRTUAL_ADDRESS va;
		char what[96];

		util_buffer_desc(&rd, 100, D3D12_RESOURCE_FLAG_NONE);
		hr = ID3D12Device_CreatePlacedResource(c->dev, heap, offsets[i], &rd, D3D12_RESOURCE_STATE_COMMON, NULL,
						       &IID_ID3D12Resource, (void **)&b);
		if (FAILED(hr)) {
			printf("bufva placed at %llu in a heap of %llu alignment: %08lx\n", (unsigned long long)offsets[i],
			       (unsigned long long)heap_align, (unsigned long)hr);
			failed++;
			continue;
		}
		va = ID3D12Resource_GetGPUVirtualAddress(b);
		if (!offsets[i])
			base = va;
		snprintf(what, sizeof(what), "placed at %llu in a heap of %llu alignment", (unsigned long long)offsets[i],
			 (unsigned long long)heap_align);
		failed += check(what, va, offsets[i] ? 64 * KIB : heap_align);
		if (base && va != base + offsets[i]) {
			printf("bufva %s: not the address at offset 0 (0x%llx) plus the offset\n", what,
			       (unsigned long long)base);
			failed++;
		}
		ID3D12Resource_Release(b);
	}
	ID3D12Heap_Release(heap);
	return failed;
}

int test_buffer_addresses(struct ctx *c)
{
	int failed = committed(c);

	failed += placed(c, 64 * KIB);
	failed += placed(c, 4 * MIB);
	return failed != 0;
}

// d3d12more system placedbuf [placedupload]
// Recreate one block after Release and compare it with previously unused
// slots in the same private heap. Reverse the order of every other pair.
enum {
	LARGE_COUNT = 6, PAIRS = 35, BUFFERS = LARGE_COUNT + 2 * PAIRS,
	LARGE_BYTES = 10752, VERTEX_BYTES = 1584, INDEX_BYTES = 768,
	BLOCK_BYTES = LARGE_COUNT * LARGE_BYTES + PAIRS * (VERTEX_BYTES + INDEX_BYTES),
	ROUNDS = 4, SAMPLES = 1 + 2 * ROUNDS
};
#define SLOT_BYTES (64 * KIB)

struct placements {
	ID3D12Heap *heap;
	ID3D12Resource *src, *dst, *buf[BUFFERS];
	ID3D12CommandAllocator *alloc;
	ID3D12GraphicsCommandList *list;
	D3D12_GPU_VIRTUAL_ADDRESS base;
	LARGE_INTEGER hz;
	BOOL in_flight;
};

struct width_slot {
	UINT bytes, inherited; // bytes in this view and previously written prefix
	UINT src, dst, shift;  // byte offsets in UPLOAD, READBACK and the placed buffer
};

static UINT buffer_bytes(UINT i)
{
	if (i < LARGE_COUNT)
		return LARGE_BYTES;
	return (i - LARGE_COUNT) % 2 ? INDEX_BYTES : VERTEX_BYTES;
}

// Distinct values even at the same offset in successive batches. The
// DEFAULT test reads a different slice of an immutable upload each time.
static int fill_words(ID3D12Resource *buf, UINT start, UINT bytes)
{
	D3D12_RANGE no_read = { 0, 0 };
	UINT *p, i;

	CHECK("map upload", ID3D12Resource_Map(buf, 0, &no_read, (void **)&p));
	for (i = 0; i < bytes / sizeof(UINT); i++)
		p[i] = 0xb0000000u + start / sizeof(UINT) + i;
	ID3D12Resource_Unmap(buf, 0, NULL);
	return 0;
}

static int finish_batch(struct ctx *c, struct placements *s, const char *test)
{
	UINT64 completed;

	s->in_flight = TRUE;
	if (util_run(c, s->list))
		return 1;
	completed = ID3D12Fence_GetCompletedValue(c->fence);
	if (completed == ~0ull || completed < c->fence_value) {
		printf("%s incomplete fence signal=%llu completed=%llu\n", test, c->fence_value, completed);
		return 1;
	}
	s->in_flight = FALSE;
	CHECK("device status", ID3D12Device_GetDeviceRemovedReason(c->dev));
	return 0;
}

static int check_contents(struct ctx *c, struct placements *s, UINT sample)
{
	D3D12_RANGE no_write = { 0, 0 };
	UINT i, offset = 0, *p, start = sample * BLOCK_BYTES;

	if (util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &s->alloc, &s->list))
		return 1;
	// All writes precede all reads so overlapping buffers cannot pass by
	// copying back the first buffer before overwriting it with the next.
	for (i = 0; i < BUFFERS; i++) {
		if (s->src) {
			// COMMON promotes to COPY_DEST on the first write.
			ID3D12GraphicsCommandList_CopyBufferRegion(s->list, s->buf[i], 0, s->src,
								    start + offset, buffer_bytes(i));
		} else if (fill_words(s->buf[i], start + offset, buffer_bytes(i))) {
			return 1;
		}
		offset += buffer_bytes(i);
	}
	for (i = 0, offset = 0; i < BUFFERS; i++) {
		if (s->src)
			util_transition(s->list, s->buf[i], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
		ID3D12GraphicsCommandList_CopyBufferRegion(s->list, s->dst, offset, s->buf[i], 0, buffer_bytes(i));
		offset += buffer_bytes(i);
	}
	if (finish_batch(c, s, "placedbuf"))
		return 1;
	CHECK("map readback", ID3D12Resource_Map(s->dst, 0, NULL, (void **)&p));
	for (i = 0; i < BLOCK_BYTES / sizeof(UINT); i++) {
		UINT expected = 0xb0000000u + start / sizeof(UINT) + i;
		if (p[i] != expected) {
			printf("placedbuf sample=%u word=%u got=%08x expected=%08x\n", sample, i, p[i], expected);
			break;
		}
	}
	ID3D12Resource_Unmap(s->dst, 0, &no_write);
	return i != BLOCK_BYTES / sizeof(UINT);
}

static UINT64 release_batch(struct placements *s)
{
	UINT64 release_ns = 0;
	UINT i;

	if (s->list)
		ID3D12GraphicsCommandList_Release(s->list);
	if (s->alloc)
		ID3D12CommandAllocator_Release(s->alloc);
	s->list = NULL;
	s->alloc = NULL;
	for (i = 0; i < BUFFERS; i++) {
		if (s->buf[i]) {
			LARGE_INTEGER begin, end;

			QueryPerformanceCounter(&begin);
			ID3D12Resource_Release(s->buf[i]);
			QueryPerformanceCounter(&end);
			release_ns += more_ns(begin, end, s->hz);
			s->buf[i] = NULL;
		}
	}
	return release_ns;
}

static int create_batch(struct ctx *c, struct placements *s, UINT sample, UINT64 first, D3D12_RESOURCE_STATES state,
			const struct width_slot *widths, UINT64 *create_ns)
{
	const char *test = widths ? "placedwidth" : "placedbuf";
	UINT i;

	for (i = 0; i < BUFFERS; i++) {
		D3D12_RESOURCE_DESC rd;
		D3D12_GPU_VIRTUAL_ADDRESS va;
		UINT64 offset = first + i * SLOT_BYTES;
		LARGE_INTEGER begin, end;
		HRESULT hr;

		util_buffer_desc(&rd, widths ? widths[i].bytes : buffer_bytes(i), D3D12_RESOURCE_FLAG_NONE);
		QueryPerformanceCounter(&begin);
		hr = ID3D12Device_CreatePlacedResource(c->dev, s->heap, offset, &rd, state, NULL,
						       &IID_ID3D12Resource, (void **)&s->buf[i]);
		QueryPerformanceCounter(&end);
		*create_ns += more_ns(begin, end, s->hz);
		if (FAILED(hr) || !s->buf[i]) {
			printf("%s CreatePlacedResource sample=%u offset=%llu hr=%08lx\n",
			       test, sample, offset, (unsigned long)hr);
			return 1;
		}
		va = ID3D12Resource_GetGPUVirtualAddress(s->buf[i]);
		if (!sample && !i)
			s->base = va;
		if (!va || va % SLOT_BYTES || va != s->base + offset) {
			printf("%s sample=%u offset=%llu va=0x%llx expected=0x%llx\n",
			       test, sample, offset, va, s->base + offset);
			return 1;
		}
		if (widths) {
			D3D12_RESOURCE_DESC actual = ID3D12Resource_GetDesc(s->buf[i]);
			if (actual.Width != rd.Width) {
				printf("placedwidth block=%u slot=%u width=%llu expected=%llu\n",
				       sample + 1, i, actual.Width, rd.Width);
				return 1;
			}
		}
	}
	return 0;
}

static int placement_batches(struct ctx *c, struct placements *s, BOOL upload_heap)
{
	const D3D12_HEAP_DESC hd = { (ROUNDS + 1) * BUFFERS * SLOT_BYTES,
				    upload_heap ? util_upload_heap : util_default_heap, SLOT_BYTES,
				    D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS };
	const D3D12_RESOURCE_STATES state = upload_heap ? D3D12_RESOURCE_STATE_GENERIC_READ : D3D12_RESOURCE_STATE_COMMON;
	const char *kind = upload_heap ? "upload" : "default";
	const char *const cases[] = { "reuse", "fresh" };
	UINT64 creates[2] = { 0 }, releases[2] = { 0 };
	UINT sample, i;

	if (!c->event || !QueryPerformanceFrequency(&s->hz) || s->hz.QuadPart <= 0) {
		printf("placedbuf missing event or timer\n");
		return 1;
	}
	CHECK("placedbuf heap", ID3D12Device_CreateHeap(c->dev, &hd, &IID_ID3D12Heap, (void **)&s->heap));
	if (util_buffer(c, &util_readback_heap, BLOCK_BYTES, D3D12_RESOURCE_FLAG_NONE,
			D3D12_RESOURCE_STATE_COPY_DEST, &s->dst))
		return 1;
	if (!upload_heap && (util_buffer(c, &util_upload_heap, SAMPLES * BLOCK_BYTES, D3D12_RESOURCE_FLAG_NONE,
					D3D12_RESOURCE_STATE_GENERIC_READ, &s->src) ||
			     fill_words(s->src, 0, SAMPLES * BLOCK_BYTES)))
		return 1;
	printf("placedbuf v=1 heap=%s rounds=%u slot_bytes=%llu heap_bytes=%llu qpc_hz=%lld\n",
	       kind, (UINT)ROUNDS, SLOT_BYTES, hd.SizeInBytes, s->hz.QuadPart);
	for (sample = 0; sample < SAMPLES; sample++) {
		UINT round = (sample + 1) / 2;
		// In odd rounds use fresh slots second, in even rounds first.
		BOOL fresh = sample % 2 != round % 2;
		UINT64 first = fresh ? round * BUFFERS * SLOT_BYTES : 0;
		UINT64 create_ns = 0, release_ns;

		if (create_batch(c, s, sample, first, state, NULL, &create_ns) || check_contents(c, s, sample))
			return 1;
		release_ns = release_batch(s);
		if (sample) {
			creates[fresh] += create_ns;
			releases[fresh] += release_ns;
		}
		printf("placedbuf sample heap=%s case=%s round=%u calls=%u create_ns=%llu release_ns=%llu first_offset=%llu "
		       "first_va=0x%llx va_ok=%u readback_bytes=%u fence=%llu\n",
		       kind, sample ? cases[fresh] : "warmup", round, (UINT)BUFFERS, create_ns, release_ns, first,
		       s->base + first, (UINT)BUFFERS, (UINT)BLOCK_BYTES, c->fence_value);
		fflush(stdout);
	}
	for (i = 0; i < ARRAYSIZE(cases); i++)
		printf("placedbuf total heap=%s case=%s rounds=%u calls=%u create_ns=%llu release_ns=%llu\n",
		       kind, cases[i], (UINT)ROUNDS, (UINT)(ROUNDS * BUFFERS), creates[i], releases[i]);
	printf("placedbuf PASS heap=%s\n", kind);
	return 0;
}

static int finish_placements(struct placements *s, int failed)
{
	// On a signal failure or timeout, leave pending resources to process exit.
	if (s->in_flight)
		return 1;
	release_batch(s);
	if (s->src)
		ID3D12Resource_Release(s->src);
	if (s->dst)
		ID3D12Resource_Release(s->dst);
	if (s->heap)
		ID3D12Heap_Release(s->heap);
	return failed;
}

int test_placed_buffers(struct ctx *c, BOOL upload_heap)
{
	struct placements s = { 0 };
	int failed = placement_batches(c, &s, upload_heap);

	return finish_placements(&s, failed);
}

// d3d12more system placedwidth. At each slot the first two widths recur,
// then a third competes for one of the two cached views. The heap stays
// alive across all blocks. No placed resource survives its block.
static const char width_order[] = "ABABCBAB";
enum { WIDTH_BLOCKS = sizeof(width_order) - 1, OVERWRITE_BYTES = 64 };

struct width_block {
	struct width_slot slot[BUFFERS];
	UINT bytes, inherited;
};

static UINT view_bytes(char kind, UINT i)
{
	if (kind == 'C')
		return LARGE_BYTES;
	if (i < LARGE_COUNT)
		return kind == 'A' ? 640 : 61440;
	return buffer_bytes(kind == 'A' ? i : (i ^ 1));
}

// An odd multiplier gives each upload word a distinct, nonzero value.
// No readback location is reused, even for an unchanged tail.
static UINT width_word(UINT byte_offset)
{
	return (byte_offset / 4 + 1) * 0x9e3779b9u;
}

static int prepare_widths(struct ctx *c, struct placements *s, struct width_block *blocks)
{
	UINT known[BUFFERS] = { 0 }, src = 0, dst = 0, n, i, *words;
	D3D12_RANGE no_read = { 0, 0 };

	for (n = 0; n < WIDTH_BLOCKS; n++) {
		for (i = 0; i < BUFFERS; i++) {
			struct width_slot *w = &blocks[n].slot[i];

			w->bytes = view_bytes(width_order[n], i);
			w->inherited = known[i] < w->bytes ? known[i] : w->bytes;
			if (known[i] < w->bytes)
				known[i] = w->bytes;
			// Leave one word before the write, straddle the midpoint,
			// or replace the last 64 bytes including the final word.
			switch ((i + n) % 3) {
			case 0: w->shift = 4; break;
			case 1: w->shift = (w->bytes - OVERWRITE_BYTES) / 2; break;
			default: w->shift = w->bytes - OVERWRITE_BYTES; break;
			}
			w->src = src;
			w->dst = dst;
			src += w->bytes + OVERWRITE_BYTES;
			dst += w->inherited + 2 * w->bytes;
			blocks[n].bytes += w->bytes;
			blocks[n].inherited += w->inherited;
		}
	}
	if (util_buffer(c, &util_readback_heap, dst, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, &s->dst) ||
	    util_buffer(c, &util_upload_heap, src, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ, &s->src))
		return 1;
	CHECK("map width upload", ID3D12Resource_Map(s->src, 0, &no_read, (void **)&words));
	for (i = 0; i < src; i += 4)
		words[i / 4] = width_word(i);
	ID3D12Resource_Unmap(s->src, 0, NULL);
	return 0;
}

static int copy_widths(struct ctx *c, struct placements *s, const struct width_slot *slots)
{
	UINT i, pass;

	if (util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &s->alloc, &s->list))
		return 1;
	// Each width has its own ExecuteCommandLists and completed fence. Read
	// only the initialized part of this buffer before its first write.
	for (i = 0; i < BUFFERS; i++) {
		const struct width_slot *w = &slots[i];

		if (w->inherited)
			ID3D12GraphicsCommandList_CopyBufferRegion(s->list, s->dst, w->dst, s->buf[i], 0, w->inherited);
	}
	for (pass = 0; pass < 2; pass++) {
		// First fill, then overwrite a subrange. Snapshot all buffers
		// after all writes of each pass, catching cross-slot aliases.
		for (i = 0; i < BUFFERS; i++) {
			const struct width_slot *w = &slots[i];

			if (pass || w->inherited)
				util_transition(s->list, s->buf[i], D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
			ID3D12GraphicsCommandList_CopyBufferRegion(s->list, s->buf[i], pass ? w->shift : 0, s->src,
								    w->src + pass * w->bytes, pass ? OVERWRITE_BYTES : w->bytes);
		}
		for (i = 0; i < BUFFERS; i++) {
			const struct width_slot *w = &slots[i];
			UINT at = w->dst + w->inherited + pass * w->bytes;

			util_transition(s->list, s->buf[i], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
			ID3D12GraphicsCommandList_CopyBufferRegion(s->list, s->dst, at, s->buf[i], 0, w->bytes);
		}
	}
	return finish_batch(c, s, "placedwidth");
}

static int verify_widths(const struct width_block *blocks, UINT n, const UINT *data)
{
	static const char *const phases[] = { "inherited", "fill", "overwrite" };
	UINT i, phase, at;

	for (i = 0; i < BUFFERS; i++) {
		const struct width_slot *w = &blocks[n].slot[i];
		const UINT *p = data + w->dst / 4;
		UINT prev = n;

		for (phase = 0; phase < ARRAYSIZE(phases); phase++) {
			UINT count = phase ? w->bytes : w->inherited;
			for (at = 0; at < count; at += 4, p++) {
				const struct width_slot *from = w;
				UINT src, expected;

				if (!phase) {
					// When growing again, the tail can come from an
					// older, wider view than the immediately preceding one.
					while (prev && blocks[prev - 1].slot[i].bytes <= at)
						prev--;
					if (!prev) {
						printf("placedwidth no writer block=%u slot=%u at=%u\n", n + 1, i, at);
						return 1;
					}
					from = &blocks[prev - 1].slot[i];
				}
				src = from->src + at;
				if (phase != 1 && at >= from->shift && at < from->shift + OVERWRITE_BYTES)
					src = from->src + from->bytes + (at - from->shift);
				expected = width_word(src);
				if (*p != expected) {
					printf("placedwidth mismatch block=%u slot=%u phase=%s width=%u at=%u got=%08x expected=%08x\n",
					       n + 1, i, phases[phase], w->bytes, at, *p, expected);
					return 1;
				}
			}
		}
	}
	return 0;
}

static int width_batches(struct ctx *c, struct placements *s)
{
	const D3D12_HEAP_DESC hd = { BUFFERS * SLOT_BYTES, util_default_heap, SLOT_BYTES, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS };
	struct width_block blocks[WIDTH_BLOCKS] = { 0 };
	D3D12_RANGE no_write = { 0, 0 };
	UINT n;

	if (!c->event || !QueryPerformanceFrequency(&s->hz) || s->hz.QuadPart <= 0) {
		printf("placedwidth missing event or timer\n");
		return 1;
	}
	CHECK("placedwidth heap", ID3D12Device_CreateHeap(c->dev, &hd, &IID_ID3D12Heap, (void **)&s->heap));
	if (prepare_widths(c, s, blocks))
		return 1;
	printf("placedwidth v=1 heap=default order=%s slot_bytes=%llu heap_bytes=%llu overwrite_bytes=%u qpc_hz=%lld\n",
	       width_order, SLOT_BYTES, hd.SizeInBytes, (UINT)OVERWRITE_BYTES, s->hz.QuadPart);
	fflush(stdout);
	for (n = 0; n < WIDTH_BLOCKS; n++) {
		const struct width_block *b = &blocks[n];
		UINT checked = 2 * b->bytes + b->inherited;
		D3D12_RANGE read = { b->slot[0].dst, b->slot[0].dst + checked };
		UINT64 create_ns = 0, release_ns;
		LARGE_INTEGER begin, end;
		UINT *data;
		int failed;

		QueryPerformanceCounter(&begin);
		if (create_batch(c, s, n, 0, D3D12_RESOURCE_STATE_COMMON, b->slot, &create_ns) ||
		    copy_widths(c, s, b->slot))
			return 1;
		CHECK("map width readback", ID3D12Resource_Map(s->dst, 0, &read, (void **)&data));
		failed = verify_widths(blocks, n, data);
		ID3D12Resource_Unmap(s->dst, 0, &no_write);
		if (failed)
			return 1;
		release_ns = release_batch(s);
		QueryPerformanceCounter(&end);
		printf("placedwidth sample heap=default block=%u case=%c calls=%u create_ns=%llu release_ns=%llu "
		       "first_offset=0 first_va=0x%llx va_ok=%u readback_bytes=%u fence=%llu "
		       "first_width=%u payload_bytes=%u inherited_bytes=%u block_ns=%llu\n",
		       n + 1, width_order[n], (UINT)BUFFERS, create_ns, release_ns, s->base, (UINT)BUFFERS,
		       checked, c->fence_value, b->slot[0].bytes, b->bytes, b->inherited,
		       more_ns(begin, end, s->hz));
		fflush(stdout);
	}
	return 0;
}

int test_placed_widths(struct ctx *c)
{
	struct placements s = { 0 };
	int failed = width_batches(c, &s);

	if (finish_placements(&s, failed))
		return 1;
	printf("placedwidth PASS heap=default\n");
	return 0;
}
