// SPDX-License-Identifier: MIT
// Run with check-driver-sources.sh. Use host memory for KMT regions and
// drive guest memory pressure, clock and completion explicitly.
#include <assert.h>
#include <stdint.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define _WIN64 1
#define M (1u << 20)
#define KOSM_HOST_PAGE 16384u
typedef uint64_t ULONG64;
typedef uint32_t obj_handle_t, ULONG;
struct WMTTextureInfo {
	int unused;
};
#include "pool-types.inc"
enum kind { K_FREE, K_HEAP, K_BUFFER, K_COMMAND_BUFFER, K_ENCODER };
struct object {
	enum kind kind;
	unsigned references;
	union {
		struct wm_kosm_obj kosm;
		void *kosm_cb, *kosm_enc;
	} u;
};
static struct object objects[128];
static bool fail_handle;
static unsigned new_object(enum kind kind)
{
	if (fail_handle)
		return 0;
	for (unsigned i = 1; i < 128; i++)
		if (!objects[i].kind) {
			objects[i] = (struct object){.kind = kind, .references = 1};
			return i;
		}
	abort();
}

static struct object *get(unsigned h, enum kind k)
{
	return h < 128 && objects[h].kind == k ? &objects[h] : NULL;
}

struct WMTHeapInfo {
	uint32_t options;
	uint64_t size;
};
struct WMTBufferInfo {
	uint64_t length, gpu_address;
	void *memory;
	uint32_t options;
};
#define WMTResourceStorageModePrivate 0x20
#define WMT_MEMPTR_SET(dst, x) ((dst) = (x))
#define pvg_log(...) ((void)0)
static unsigned next_host;
static bool destroyed[8192], fail_create, fail_write;
static bool probe_heap_base(uint64_t size, uint64_t align, uint32_t *id, uint64_t *total,
			    uint64_t *shift, uint64_t *gpu)
{
	*id = ++next_host;
	*total = size + align;
	*shift = align;
	*gpu = ((uint64_t)*id << 34) + align;
	return true;
}

static bool create_host_buffer(unsigned heap_id, uint64_t offset, uint64_t length,
			       unsigned options, uint32_t *id, uint64_t *gpu)
{
	assert(length && !options);
	if (fail_create)
		return false;
	*id = ++next_host;
	*gpu = ((uint64_t)heap_id << 34) + offset;
	return true;
}

static bool wm_kosm_ring_write(const uint32_t *rec, size_t size)
{
	assert(size == 8 && rec[1] && rec[1] <= next_host);
	if (fail_write)
		return false;
	assert(rec[1] < sizeof(destroyed) / sizeof(*destroyed) && !destroyed[rec[1]]);
	destroyed[rec[1]] = true;
	return true;
}
#define wm_kosm_free_cb(...) abort()
#define wm_kosm_free_enc(...) abort()
#define wm_kosm_priv_free_deferred(...) abort()
#define wm_surface_release(...) abort()
#define KOSM_HDR(...) 0u
#define wm_kosm_free_id(id) assert(destroyed[id])
#define wm_umd_line(s) assert(strstr((s), "placed_v2 ") == (s))
static uint64_t next_commit_no, completed, ticks = 1000, avail = 4096ull * M;
static unsigned uncommitted_work_cbs, waits;
static void wm_kosm_wait_queue(uint64_t commit, uint64_t timeout)
{
	assert(commit == next_commit_no && timeout);
	waits++;
	completed = commit;
}

static uint64_t wm_kosm_completed(void) { return completed; }
void wm_kosm_reap(void);
typedef struct {
	unsigned dwLength;
	uint64_t ullAvailPhys;
} MEMORYSTATUSEX;
#define GetTickCount64() ticks
static const char *opt;
static unsigned GetEnvironmentVariableA(const char *name, char *out, unsigned cap)
{
	assert(!strcmp(name, "RUXN_HEAP_POOL") || !strcmp(name, "RUXN_PLACED_BUFFERS"));
	if (!opt)
		return 0;
	if (strlen(opt) >= cap)
		return strlen(opt) + 1;
	strcpy(out, opt);
	return strlen(opt);
}

static bool fail_status;
static bool GlobalMemoryStatusEx(MEMORYSTATUSEX *m)
{
	assert(m->dwLength == sizeof *m);
	if (fail_status)
		return false;
	m->ullAvailPhys = avail;
	return true;
}

struct ruxnwddm_escape_kosm_region_free {
	uint32_t region, serial;
};
#define RUXNWDDM_ESCAPE_KOSM_REGION_FREE 1
struct region {
	uint8_t *base;
	uint64_t size, gpu;
	uint32_t serial;
};
static struct region regions[128];
static unsigned ids, live, attempts;
static bool fail_free, fail_pool;
static uint32_t skew = KOSM_HOST_PAGE;
static bool wm_kosm_region_alloc_guest(uint64_t size, bool wc, bool streams, uint32_t *id, uint32_t *serial,
				       uint64_t *gpu, void **cpu)
{
	assert(!wc && (!streams || size == 4 * M));
	if (fail_pool && size == 36 * M)
		return false;
	*id = ++ids;
	assert(ids < 128);
	*serial = ids + 500;
	*gpu = 0x100000000ull + ids * 0x10000000ull + skew;
	*cpu = calloc(1, size);
	assert(*cpu);
	regions[ids] = (struct region){*cpu, size, *gpu, *serial};
	live++;
	return true;
}

static bool pvg_kmt_kosm_escape(int op, struct ruxnwddm_escape_kosm_region_free *rf, size_t n, void *status)
{
	assert(op == 1 && n == sizeof *rf && !status && rf->region <= ids);
	struct region *r = &regions[rf->region];
	assert(r->base && rf->serial == r->serial);
	attempts++;
	if (fail_free)
		return false;
	free(r->base);
	r->base = NULL;
	live--;
	return true;
}

struct kosm_ref {
	uint32_t region, offset;
};
#define KOSM_REF_BUFFER_BIT 0x80000000u
#include "pool.inc"
#define K(h) objects[h].u.kosm
static void release(unsigned h)
{
	assert(h && h < 128 && objects[h].references);
	if (--objects[h].references == 0) {
		unsigned parent = wm_kosm_destroy_object(h);
		objects[h].kind = K_FREE;
		if (parent)
			release(parent);
	}
}

static unsigned heap(uint64_t size) { return wm_kosm_new_heap(&(struct WMTHeapInfo){.size = size}); }
static void step(unsigned ms)
{
	ticks += ms;
	wm_kosm_reap();
}

static void empty(void)
{
	assert(!live && !heap_slabs && !retire_count && retire_earliest == UINT64_MAX);
	for (unsigned i = 0; i < 128; i++)
		assert(!objects[i].kind);
}

static void check_lifetime(void)
{
	unsigned h = heap(8 * M), n = heap(8 * M);
	assert(h && n && K(h).slab && K(h).slab == K(n).slab);
	uint8_t *p = K(h).cpu_va, *q = K(n).cpu_va;
	assert(q == p + 8 * M);
	memset(p, 0xbd, 8 * M);
	q[0] = 0xfa;
	struct WMTBufferInfo b = {.length = 65536};
	unsigned offset = 8 * M - b.length;
	unsigned child = wm_kosm_heap_new_buffer(h, &b, offset);
	assert(child && objects[h].references == 2 && !K(child).slab);
	assert(K(child).slab_offset == K(h).slab_offset + offset && b.memory == p + offset);
	assert(b.gpu_address == K(h).gpu_address + offset);
	assert(!wm_kosm_heap_new_buffer(h, &b, offset + 1));
	assert(!wm_kosm_heap_new_buffer(h, &b, UINT64_MAX));
	struct kosm_ref ref;
	uint64_t gpu, remaining;
	assert(wm_kosm_buf_info(child, 512, &ref, &gpu, &remaining, NULL));
	assert(ref.region == K(h).region_id && ref.offset == K(h).slab_offset + offset + 512);
	assert(gpu == b.gpu_address + 512 && remaining == b.length - 512);
	release(h);
	assert(objects[h].references == 1 && !retire_count);
	wm_kosm_uncommitted_inc();
	release(child);
	assert(retire_count == 1 && retire_earliest == 1);
	wm_kosm_uncommitted_dec();
	assert(wm_kosm_next_commit_no() == 1);
	avail = 1;
	step(4000);
	unsigned busy = heap(8 * M);
	assert(busy && K(busy).cpu_va != p && *p == 0xbd && *q == 0xfa);
	completed = 1;
	step(250);
	unsigned again = heap(8 * M);
	assert(again && K(again).cpu_va == p && *q == 0xfa);
	for (unsigned i = 0; i < 8 * M; i++)
		assert(!p[i]);
	release(again);
	release(n);
	release(busy);
	avail = 256 * M;
	step(250);
	assert(heap_slabs == 1);
	avail--;
	step(249);
	assert(heap_slabs == 1);
	step(1);
	empty();
	avail = 4096ull * M;
	puts("PASS child offsets + bounds, heap references, incomplete GPU, full zeroing, adjacent marker, "
	     "256 MiB pressure and 250 ms throttle");
}

static void check_expiry(void)
{
	unsigned h = heap(4 * M);
	assert(h && K(h).slab);
	unsigned id = K(h).region_id;
	release(h);
	step(2750);
	assert(heap_slabs == 1);
	h = heap(4 * M + 1);
	assert(h && K(h).region_id == id && !K(h).slab->empty_since);
	step(4000);
	assert(heap_slabs == 1);
	release(h);
	step(2750);
	assert(heap_slabs == 1);
	fail_free = true;
	unsigned a = attempts;
	step(250);
	assert(attempts == a + 1 && heap_slabs == 1 && live == 1 && regions[id].base);
	fail_free = false;
	step(250);
	assert(attempts == a + 2 && !regions[id].base);
	empty();
	puts("PASS reuse resets timer, 3000 ms expiry on reap, failed REGION_FREE retained and retried");
}

struct slice {
	struct wm_kosm_slab *s;
	uint32_t id, off, len;
	uint64_t gpu;
	void *p;
};
static bool take(struct slice *a)
{
	return wm_kosm_shared_alloc(8 * M, 4 * M, true, &a->s, &a->id, &a->off, &a->len, &a->gpu, &a->p);
}

static void put(struct slice *a, uint64_t after)
{
	wm_kosm_shared_free_deferred(a->s, a->off, a->len, after);
}

static void check_limit(void)
{
	struct slice t[33];
	for (unsigned i = 0; i < 32; i++) {
		struct slice *a = &t[i];
		assert(take(a));
		struct region *r = &regions[a->id];
		assert(r->size == 36 * M && a->off + a->len <= r->size && a->len == 8 * M);
		assert(a->p == r->base + a->off && a->gpu == r->gpu + a->off && !(a->gpu % (4 * M)));
		assert(heap_slabs == 1 + i / 4);
		for (unsigned j = 0; j < i; j++)
			assert(a->gpu + a->len <= t[j].gpu || t[j].gpu + t[j].len <= a->gpu);
	}
	assert(live == 8 && !take(&t[32]));
	unsigned extra = heap(8 * M);
	assert(extra && K(extra).own_region && !K(extra).slab && regions[K(extra).region_id].size == 12 * M);
	release(extra);
	uint64_t early = wm_kosm_next_commit_no(), late = wm_kosm_next_commit_no();
	for (unsigned i = 0; i < 32; i++)
		put(&t[(i * 13) % 32], (i % 2) ? early : late);
	assert(retire_count == 32 && retire_earliest == early);
	avail = 1;
	step(5000);
	assert(heap_slabs == 8 && !take(&t[32]));
	completed = early;
	step(250);
	assert(retire_count == 16 && retire_earliest == late);
	assert(take(&t[32]) && t[32].gpu == t[1].gpu);
	put(&t[32], late);
	completed = late;
	step(250);
	assert(!retire_count);
	step(250);
	empty();
	avail = 4096ull * M;
	printf("PASS skew=%u, 32 slices / 8 slabs, dedicated fallback, out-of-order retirement, coalescing\n",
	       skew);
}

static void check_fallback(void)
{
	fail_handle = true;
	assert(!heap(8 * M));
	fail_handle = false;
	step(3000);
	empty();
	fail_pool = true;
	unsigned h = heap(8 * M);
	fail_pool = false;
	assert(h && K(h).own_region && !K(h).slab);
	release(h);
	empty();
	h = heap(4 * M - 1);
	assert(h && K(h).own_region);
	release(h);
	h = heap(8 * M + 1);
	assert(h && K(h).own_region);
	release(h);
	empty();
	puts("PASS failed handle cleanup, failed pool reservation, size boundaries");
}

static void check_classes(void)
{
	unsigned h = heap(8 * M);
	uint32_t sid, soff, cap, rid, off, len;
	void *sva, *va;
	struct wm_kosm_slab *plain;
	assert(wm_kosm_stream_chunk_alloc(&sid, &soff, &cap, &sva));
	assert(wm_kosm_inline_alloc(4096, &rid, &off, &va, 0, &plain, &len));
	assert(sid != rid && sid != K(h).region_id && rid != K(h).region_id);
	assert(regions[sid].size == 4 * M && regions[rid].size == 16 * M);
	assert(count_slabs_kind(true) == 1 && count_slabs_kind(false) == 1);
	uint64_t last = wm_kosm_next_commit_no();
	wm_kosm_stream_chunk_retire(sid, soff, cap, last);
	wm_kosm_inline_retire(plain, off, len, last);
	release(h);
	completed = last;
	step(250);
	step(3000);
	assert(!heap_slabs && live == 2 && regions[rid].base && regions[sid].base);
	for (unsigned i = 0; i < MOST_SLABS; i++)
		if (slabs[i].used)
			free(slabs[i].va);
	puts("PASS independent stream, inline and heap pools, normal caches retained on heap trim");
}

static void check_opt_in(void)
{
	const char *disabled[] = {NULL, "", "0", "true", "11", "1 "};
	for (unsigned i = 0; i < sizeof disabled / sizeof *disabled; i++) {
		opt = disabled[i];
		unsigned h = heap(8 * M);
		assert(h && K(h).own_region && !K(h).slab);
		release(h);
		empty();
	}
	opt = "1";
	avail = 256 * M - 1;
	unsigned h = heap(8 * M);
	assert(h && K(h).own_region);
	release(h);
	empty();
	avail = 4096ull * M;
	fail_status = true;
	h = heap(4 * M);
	assert(h && K(h).own_region);
	release(h);
	empty();
	fail_status = false;
	puts("PASS opt-in, pressure and unavailable memory status");
}

static void check_pending(void)
{
	unsigned h = heap(8 * M);
	void *p = K(h).cpu_va;
	wm_kosm_uncommitted_inc();
	wm_kosm_uncommitted_inc();
	release(h);
	completed = wm_kosm_next_commit_no();
	wm_kosm_uncommitted_dec();
	step(4000);
	unsigned other = heap(8 * M);
	assert(K(other).cpu_va != p && retire_count == 1);
	uint64_t last = wm_kosm_next_commit_no();
	wm_kosm_uncommitted_dec();
	step(4000);
	assert(retire_count == 1);
	completed = last;
	step(250);
	h = heap(8 * M);
	assert(K(h).cpu_va == p && !retire_count);
	release(h);
	release(other);
	step(3000);
	empty();
	puts("PASS simultaneous open command buffers and delayed completion");
}

static void check_stress(void)
{
	struct slice t[16] = {0};
	for (unsigned i = 0; i < 4096; i++) {
		struct slice *a = &t[(i * 13) % 16];
		if (i >= 16) {
			assert(*(uint8_t *)a->p == (uint8_t)(i - 16));
			put(a, wm_kosm_next_commit_no());
			if (next_commit_no > completed + 3)
				completed = next_commit_no - 3;
			step(1);
		}
		unsigned size = 4 * M + (i * 7919u) % (4 * M + 1);
		assert(
		    wm_kosm_shared_alloc(size, 4 * M, true, &a->s, &a->id, &a->off, &a->len, &a->gpu, &a->p));
		assert(a->len >= size && !(a->gpu % (4 * M)));
		for (unsigned j = 0; j < retire_count; j++)
			assert(a->s != retires[j].slab || a->off + a->len <= retires[j].offset ||
			       retires[j].offset + retires[j].length <= a->off);
		*(uint8_t *)a->p = (uint8_t)i;
	}
	completed = next_commit_no;
	for (unsigned i = 0; i < 16; i++)
		put(&t[i], completed);
	step(250);
	step(3000);
	empty();
	puts("PASS 4096 mixed-size allocations with three pending submissions");
}
// Fill the retirement queue with real inline allocations. Enqueuing
// the last heap must drain the queue first and preserve its slice.
static void check_full_queue(void)
{
	unsigned h = heap(8 * M);
	void *base = K(h).cpu_va;
	uint64_t commit = wm_kosm_next_commit_no();

	for (unsigned i = 0; i < MOST_RETIRE; i++) {
		uint32_t region, off, len;
		void *va;
		struct wm_kosm_slab *plain;

		assert(wm_kosm_inline_alloc(256, &region, &off, &va, 0, &plain, &len));
		wm_kosm_inline_retire(plain, off, len, commit);
	}
	assert(retire_count == MOST_RETIRE && !waits);
	release(h);
	assert(waits == 1 && retire_count == 1 && completed == commit);
	step(250);
	h = heap(8 * M);
	assert(!retire_count && K(h).cpu_va == base);
	release(h);
	step(3000);
	assert(!heap_slabs && live == 1);
	puts("PASS full retirement queue drains before heap retirement");
}

static unsigned placed_buffer(unsigned h, unsigned off, unsigned bytes)
{
	struct WMTBufferInfo b = {.length = bytes};
	unsigned child = wm_kosm_heap_new_buffer(h, &b, off);

	if (child) {
		assert(!b.memory && b.gpu_address == K(h).gpu_address + off);
		assert(!destroyed[K(child).id] && K(child).size == bytes);
	}
	return child;
}

static unsigned place(unsigned h, unsigned off, unsigned bytes)
{
	unsigned child = placed_buffer(h, off, bytes);
	unsigned id = K(child).id;

	assert(child && id);
	release(child);
	return id;
}

static void check_placed_buffers(void)
{
	const struct WMTHeapInfo desc = {.options = WMTResourceStorageModePrivate, .size = 128 * M};
	const unsigned unit = PLACED_UNIT;
	completed = next_commit_no;
	for (unsigned mode = 0; mode <= 2; mode++) {
		opt = mode == 2 ? "2" : mode ? "1" : NULL;
		placed_checked = false;
		placed_slots = 0;
		unsigned h = wm_kosm_new_heap(&desc);
		unsigned a = place(h, 0, 640);
		assert((place(h, 0, 640) == a) == (mode != 0));
		unsigned b = place(h, 0, 61440);
		assert(a != b && (place(h, 0, 640) == a) == (mode == 2));
		assert((place(h, 0, 61440) == b) == (mode == 2));
		release(h);
		assert(!placed_idle);
	}

	unsigned h = wm_kosm_new_heap(&desc);
	unsigned a = place(h, 0, 640), b = place(h, 0, 61440);
	assert(place(h, 0, 640) == a);
	unsigned c = place(h, 0, 768);
	assert(destroyed[b] && !destroyed[a] && !destroyed[c]);
	assert(place(h, 0, 640) == a);
	// A later write through the shorter view also gates the longer one.
	wm_kosm_next_commit_no();
	assert(place(h, 0, 640) == a);
	assert(place(h, 0, 768) != c && !destroyed[c]);
	completed = next_commit_no;
	step(1);
	assert(destroyed[c] && destroyed[a]);
	a = place(h, unit, 640);
	b = place(h, unit, 768);
	unsigned x = placed_buffer(h, unit, 640);
	assert(K(x).id == a);
	wm_kosm_uncommitted_inc();
	release(x);
	assert(!destroyed[a] && !destroyed[b]);
	wm_kosm_uncommitted_dec();
	completed = wm_kosm_next_commit_no();
	step(1);
	assert(destroyed[a] && destroyed[b]);
	x = placed_buffer(h, unit, 640);
	unsigned y = placed_buffer(h, unit, 640);
	assert(K(x).id != K(y).id);
	release(x);
	release(y);
	a = place(h, 2 * unit, 640);
	b = place(h, 3 * unit, 640);
	place(h, 3 * unit - 1, 2);
	assert(destroyed[a] && destroyed[b]);
	a = place(h, 0, 640);
	struct WMTBufferInfo other = {.length = 640, .options = 1};
	x = wm_kosm_heap_new_buffer(h, &other, 0);
	assert(K(x).id != a && destroyed[a]);
	release(x);
	a = place(h, 0, 640);
	fail_handle = true;
	assert(!placed_buffer(h, 0, 640) && destroyed[a]);
	fail_handle = false;
	fail_create = true;
	assert(!placed_buffer(h, 0, 1024));
	fail_create = false;
	for (unsigned i = 0; i < PLACED_COUNT; ++i) {
		place(h, i * unit, 640);
		place(h, i * unit, 61440);
	}
	assert(placed_idle == PLACED_COUNT && placed_peak == PLACED_COUNT);
	fail_write = true;
	assert(!wm_kosm_placed_reclaim() && placed_idle == PLACED_COUNT);
	fail_write = false;
	assert(wm_kosm_placed_reclaim() && placed_idle == PLACED_COUNT - 1);
	release(h);
	assert(!placed_idle && !retire_count);
	for (unsigned i = 1; i <= next_host; ++i)
		assert(destroyed[i]);
	puts("PASS private placed buffers, two lengths, retirement, limits and pressure");
}

int main(void)
{
	check_opt_in();
	check_lifetime();
	check_expiry();
	uint32_t shifts[] = {0, KOSM_HOST_PAGE, 65536, 4 * M - KOSM_HOST_PAGE};
	for (unsigned i = 0; i < 4; i++) {
		skew = shifts[i];
		check_limit();
	}
	check_fallback();
	check_pending();
	check_stress();
	check_full_queue();
	check_classes();
	check_placed_buffers();
}
