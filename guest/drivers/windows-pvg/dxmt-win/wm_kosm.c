// SPDX-License-Identifier: MIT
//
// Kosmodrom BAR 4 transport for winemetal.dll: context open, ring/doorbell,
// ID & serial allocation, waits, guest slabs, staging ring, and reaping.

#include "wm_internal.h"
#include "wm_kosm.h"
#include "ruxnwddm_escape.h"

#ifdef _WIN64
#define SLAB_BYTES		(16u << 20)
#define STREAM_SLAB_BYTES	(4u << 20)
#define STAGE_BYTES		(4u << 20)
#else
#define SLAB_BYTES		(4u << 20)
#define STREAM_SLAB_BYTES	(1u << 20)
#define STAGE_BYTES		(1u << 20)
#endif
#define STREAM_CHUNK_BYTES	(256u << 10)
#define MOST_SLABS		256u
#define MOST_FREE_BLOCKS	1024u
#define MOST_STAGE_RECS		1024u
#define MOST_RETIRE		4096u

struct slab_block {
	uint32_t offset;
	uint32_t length;
};

struct wm_kosm_slab {
	bool used;
	bool streams;
	uint32_t region_id;
	uint32_t region_serial;
	uint32_t size;
	uint64_t gpu_base;
	uint8_t *va;
	struct slab_block free[MOST_FREE_BLOCKS];
	unsigned free_count;
};

enum retire_kind {
	RETIRE_ID,
	RETIRE_SLAB_BLOCK,
	RETIRE_REGION,
};

struct retire_item {
	enum retire_kind kind;
	uint64_t after_commit;
	uint32_t id;
	uint32_t serial;
	struct wm_kosm_slab *slab;
	uint32_t offset;
	uint32_t length;
};

struct stage_entry {
	uint32_t end_off;
	uint64_t ring_pos;
};

// Whether this process has its context: set once, by wm_kosm_try_open.
static bool connected;

static const struct kosm_device_page *dp;
static struct kosm_ctx_header *hdr;
static volatile uint32_t *doorbell;
static uint8_t *ring;
static uint32_t ring_size, ring_mask;
static struct kosm_value_slot *values;
static volatile uint64_t *events;
static uint32_t values_count, events_count;

static uint64_t ring_head, cached_tail, next_commit_no;
static unsigned uncommitted_work_cbs;
static uint32_t vs_table_id, fs_table_id, cs_table_id, os_table_id, ms_table_id;
static uint32_t resolve_fence_id, kosm_version;

static uint32_t next_low_id = 1, next_high_id;
static uint32_t *free_low_ids, *free_high_ids;
static unsigned free_low_count, free_low_cap, free_high_count, free_high_cap;
static uint32_t next_serial = 1, next_event_slot;

static struct wm_kosm_slab slabs[MOST_SLABS];
static struct retire_item retires[MOST_RETIRE];
static unsigned retire_count;

static uint32_t stage_region_id, stage_region_serial;
static uint8_t *stage_va;
static uint32_t stage_head, stage_tail;
static struct stage_entry stage_q[MOST_STAGE_RECS];
static unsigned stage_q_head, stage_q_count;

static ULONG64 align_up_u64(ULONG64 v, ULONG64 a)
{
	return (v + a - 1) & ~(a - 1);
}

uint64_t wm_kosm_working_set(void)
{
	return dp ? dp->caps.recommended_working_set : (8ull << 30);
}

uint64_t wm_kosm_allocated_bytes(void)
{
	return hdr ? __atomic_load_n(&hdr->allocated_bytes, __ATOMIC_RELAXED) : 0;
}

uint64_t wm_kosm_completed(void)
{
	return hdr ? __atomic_load_n(&hdr->completed[0], __ATOMIC_ACQUIRE) : 0;
}

uint64_t wm_kosm_last_commit(void)
{
	return next_commit_no;
}

uint64_t wm_kosm_next_commit_no(void)
{
	return ++next_commit_no;
}

uint64_t wm_kosm_destroy_commit_no(void)
{
	return next_commit_no + (uncommitted_work_cbs ? 1u : 0u);
}

void wm_kosm_uncommitted_inc(void)
{
	uncommitted_work_cbs++;
}

void wm_kosm_uncommitted_dec(void)
{
	if (uncommitted_work_cbs)
		uncommitted_work_cbs--;
}

uint32_t wm_kosm_vs_table(void) { return vs_table_id; }
uint32_t wm_kosm_fs_table(void) { return fs_table_id; }
uint32_t wm_kosm_cs_table(void) { return cs_table_id; }
uint32_t wm_kosm_os_table(void) { return os_table_id; }
uint32_t wm_kosm_ms_table(void) { return ms_table_id; }
uint32_t wm_kosm_resolve_fence(void) { return resolve_fence_id; }
const struct kosm_device_page *wm_kosm_device_page(void) { return connected ? dp : NULL; }
uint32_t wm_kosm_version(void) { return kosm_version; }

uint32_t wm_kosm_next_serial(void)
{
	uint32_t s = next_serial++;

	if (!next_serial)
		next_serial = 1;
	return s;
}

uint32_t wm_kosm_alloc_id(bool need_value_slot)
{
	if (need_value_slot) {
		if (free_low_count)
			return free_low_ids[--free_low_count];
		if (next_low_id < values_count)
			return next_low_id++;
		return 0;
	}
	if (free_high_count)
		return free_high_ids[--free_high_count];
	if (next_high_id <= KOSM_ID_MAX)
		return next_high_id++;
	if (free_low_count)
		return free_low_ids[--free_low_count];
	if (next_low_id < values_count)
		return next_low_id++;
	return 0;
}

void wm_kosm_free_id(uint32_t id)
{
	if (!id || id > KOSM_ID_MAX)
		return;
	if (id < values_count) {
		if (free_low_count == free_low_cap) {
			unsigned cap = free_low_cap ? free_low_cap * 2 : 1024;
			uint32_t *m = realloc(free_low_ids, cap * sizeof(*m));

			if (!m)
				return;
			free_low_ids = m;
			free_low_cap = cap;
		}
		free_low_ids[free_low_count++] = id;
	} else {
		if (free_high_count == free_high_cap) {
			unsigned cap = free_high_cap ? free_high_cap * 2 : 1024;
			uint32_t *m = realloc(free_high_ids, cap * sizeof(*m));

			if (!m)
				return;
			free_high_ids = m;
			free_high_cap = cap;
		}
		free_high_ids[free_high_count++] = id;
	}
}

uint32_t wm_kosm_alloc_event_slot(void)
{
	uint32_t usable = events_count > KOSM_GATE_SLOTS ? events_count - KOSM_GATE_SLOTS : events_count;

	if (!usable)
		return UINT32_MAX;
	return (next_event_slot++) % usable;
}

bool wm_kosm_has_error(char *why, size_t size)
{
	uint32_t st;

	if (!hdr)
		return false;
	st = __atomic_load_n(&hdr->state, __ATOMIC_ACQUIRE);
	if (st == KOSM_STATE_OK)
		return false;
	if (why && size)
		snprintf(why, size, "kosm context state %u error %u op 0x%x detail %u",
			 st, hdr->error, hdr->error_op, hdr->error_detail);
	return true;
}

void wm_kosm_publish(void)
{
	struct ruxnwddm_escape_kosm_doorbell db;

	if (!hdr)
		return;
	__atomic_store_n(&hdr->ring_head, ring_head, __ATOMIC_RELEASE);
	__atomic_thread_fence(__ATOMIC_SEQ_CST);
	if (dp && __atomic_load_n(&dp->helper_sleeping, __ATOMIC_RELAXED) != 0) {
		if (doorbell) {
			*doorbell = 1;
		} else {
			memset(&db, 0, sizeof(db));
			pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_DOORBELL, &db, sizeof(db), NULL);
		}
	}
}

static bool ring_wait_room(uint64_t need)
{
	uint64_t target;

	if (need > ring_size)
		return false;
	target = ring_head - (ring_size - need);
	for (unsigned i = 0; i < 200; i++) {
		cached_tail = __atomic_load_n(&hdr->ring_tail, __ATOMIC_ACQUIRE);
		if (ring_head - cached_tail <= ring_size - need)
			return true;
		YieldProcessor();
	}
	wm_kosm_publish();
	for (;;) {
		struct ruxnwddm_escape_kosm_wait w;
		LONG st = 0;

		if (__atomic_load_n(&hdr->state, __ATOMIC_ACQUIRE) != KOSM_STATE_OK)
			return false;
		cached_tail = __atomic_load_n(&hdr->ring_tail, __ATOMIC_ACQUIRE);
		if (ring_head - cached_tail <= ring_size - need)
			return true;
		memset(&w, 0, sizeof(w));
		w.what = KOSM_WAIT_CONSUMED;
		w.value = target;
		w.timeout_ns = 1000000000LL;
		if (!pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_WAIT, &w, sizeof(w), &st) &&
		    st != 0x00000102L /* STATUS_TIMEOUT */)
			return false;
	}
}

bool wm_kosm_ring_write(const void *rec, uint32_t bytes)
{
	uint32_t idx;

	if (!hdr || !bytes || (bytes & 3) || bytes > ring_size / 2)
		return false;
	if (__atomic_load_n(&hdr->state, __ATOMIC_ACQUIRE) != KOSM_STATE_OK)
		return false;
	idx = (uint32_t)(ring_head & ring_mask);
	if (bytes > ring_size - idx) {
		uint32_t pad_bytes = ring_size - idx;

		if (ring_size - (ring_head - cached_tail) < pad_bytes + bytes) {
			cached_tail = __atomic_load_n(&hdr->ring_tail, __ATOMIC_ACQUIRE);
			if (ring_size - (ring_head - cached_tail) < pad_bytes + bytes &&
			    !ring_wait_room(pad_bytes + bytes))
				return false;
		}
		*(uint32_t *)(ring + idx) = KOSM_HDR(KOSM_OP_PAD, 0, 0);
		if (pad_bytes > 4)
			memset(ring + idx + 4, 0, pad_bytes - 4);
		ring_head += pad_bytes;
	} else if (ring_size - (ring_head - cached_tail) < bytes) {
		cached_tail = __atomic_load_n(&hdr->ring_tail, __ATOMIC_ACQUIRE);
		if (ring_size - (ring_head - cached_tail) < bytes && !ring_wait_room(bytes))
			return false;
	}
	memcpy(ring + (ring_head & ring_mask), rec, bytes);
	ring_head += bytes;
	return true;
}

bool wm_kosm_wait_value(uint32_t id, uint32_t serial, uint64_t *val_out, uint32_t *status_out)
{
	const struct kosm_value_slot *slot;
	uint64_t seq;

	if (!hdr || id >= values_count)
		return false;
	slot = &values[id];
	if (__atomic_load_n(&slot->serial, __ATOMIC_ACQUIRE) == serial)
		goto done;
	wm_kosm_publish();
	for (unsigned i = 0; i < 400; i++) {
		if (__atomic_load_n(&slot->serial, __ATOMIC_ACQUIRE) == serial)
			goto done;
		if (__atomic_load_n(&hdr->state, __ATOMIC_ACQUIRE) != KOSM_STATE_OK)
			return false;
		YieldProcessor();
	}
	for (;;) {
		struct ruxnwddm_escape_kosm_wait w;
		LONG st = 0;

		if (__atomic_load_n(&slot->serial, __ATOMIC_ACQUIRE) == serial)
			goto done;
		if (__atomic_load_n(&hdr->state, __ATOMIC_ACQUIRE) != KOSM_STATE_OK)
			return false;
		seq = __atomic_load_n(&hdr->values_seq, __ATOMIC_ACQUIRE);
		if (__atomic_load_n(&slot->serial, __ATOMIC_ACQUIRE) == serial)
			goto done;
		memset(&w, 0, sizeof(w));
		w.what = KOSM_WAIT_VALUE;
		w.value = seq;
		w.timeout_ns = 5000000000LL;
		if (!pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_WAIT, &w, sizeof(w), &st) &&
		    st != 0x00000102L /* STATUS_TIMEOUT */)
			return false;
	}
done:
	if (val_out)
		*val_out = slot->value;
	if (status_out)
		*status_out = slot->status;
	return true;
}

bool wm_kosm_wait_queue(uint64_t commit_no, uint64_t timeout_ns)
{
	struct ruxnwddm_escape_kosm_wait w;
	LONG st = 0;

	if (!commit_no || wm_kosm_completed() >= commit_no)
		return true;
	for (unsigned i = 0; i < 200; i++) {
		if (wm_kosm_completed() >= commit_no)
			return true;
		if (wm_kosm_has_error(NULL, 0))
			return false;
		YieldProcessor();
	}
	memset(&w, 0, sizeof(w));
	w.what = KOSM_WAIT_QUEUE;
	w.index = 0;
	w.value = commit_no;
	w.timeout_ns = (LONGLONG)timeout_ns;
	pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_WAIT, &w, sizeof(w), &st);
	return wm_kosm_completed() >= commit_no;
}

uint64_t wm_kosm_read_event(uint32_t slot)
{
	if (!events || slot >= events_count)
		return 0;
	return __atomic_load_n(&events[slot], __ATOMIC_ACQUIRE);
}

bool wm_kosm_wait_event(uint32_t slot, uint64_t value, uint64_t timeout_ms)
{
	struct ruxnwddm_escape_kosm_wait w;
	LONG st = 0;

	if (!events || slot >= events_count)
		return false;
	if (wm_kosm_read_event(slot) >= value)
		return true;
	if (!timeout_ms)
		return false;
	for (unsigned i = 0; i < 100; i++) {
		if (wm_kosm_read_event(slot) >= value)
			return true;
		YieldProcessor();
	}
	memset(&w, 0, sizeof(w));
	w.what = KOSM_WAIT_EVENT;
	w.index = slot;
	w.value = value;
	w.timeout_ns = timeout_ms == ~0ULL ? 30000000000LL : (LONGLONG)(timeout_ms * 1000000ULL);
	pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_WAIT, &w, sizeof(w), &st);
	return wm_kosm_read_event(slot) >= value;
}

bool wm_kosm_bind_event(uint32_t slot, uint64_t value, HANDLE win32_event)
{
	struct ruxnwddm_escape_kosm_event_bind b;
	LONG st = 0;

	if (!events || slot >= events_count || !win32_event)
		return false;
	memset(&b, 0, sizeof(b));
	b.what = KOSM_WAIT_EVENT;
	b.index = slot;
	b.value = value;
	b.event_handle = (ULONG_PTR)win32_event;
	return pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_EVENT_BIND, &b, sizeof(b), &st);
}

static bool wait_region_ready(uint32_t reg_id, uint32_t serial,
			      const struct kosm_region_slot **slot_out)
{
	const struct kosm_region_slot *slot;

	if (!hdr || !reg_id || reg_id >= hdr->regions_count)
		return false;
	slot = (const struct kosm_region_slot *)((const uint8_t *)hdr + hdr->regions_offset) + reg_id;
	if (__atomic_load_n(&slot->serial, __ATOMIC_ACQUIRE) == serial)
		goto done;
	for (unsigned i = 0; i < 400; i++) {
		if (__atomic_load_n(&slot->serial, __ATOMIC_ACQUIRE) == serial)
			goto done;
		if (__atomic_load_n(&hdr->state, __ATOMIC_ACQUIRE) != KOSM_STATE_OK)
			return false;
		YieldProcessor();
	}
	for (;;) {
		struct ruxnwddm_escape_kosm_wait w;
		LONG st = 0;
		uint64_t seq;

		if (__atomic_load_n(&slot->serial, __ATOMIC_ACQUIRE) == serial)
			goto done;
		if (__atomic_load_n(&hdr->state, __ATOMIC_ACQUIRE) != KOSM_STATE_OK)
			return false;
		seq = __atomic_load_n(&hdr->values_seq, __ATOMIC_ACQUIRE);
		if (__atomic_load_n(&slot->serial, __ATOMIC_ACQUIRE) == serial)
			goto done;
		memset(&w, 0, sizeof(w));
		w.what = KOSM_WAIT_VALUE;
		w.value = seq;
		w.timeout_ns = 5000000000LL;
		if (!pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_WAIT, &w, sizeof(w), &st) &&
		    st != 0x00000102L /* STATUS_TIMEOUT */)
			return false;
	}
done:
	*slot_out = slot;
	return true;
}

bool wm_kosm_region_alloc_guest(uint64_t size, bool wc, bool streams,
				uint32_t *region_out, uint32_t *serial_out,
				uint64_t *gpu_base_out, void **va_out)
{
	struct ruxnwddm_escape_kosm_region reg;
	const struct kosm_region_slot *slot = NULL;
	LONG st = 0;
	uint64_t aligned = align_up_u64(size ? size : KOSM_HOST_PAGE, KOSM_HOST_PAGE);

	memset(&reg, 0, sizeof(reg));
	reg.size = aligned;
	reg.kind = KOSM_REGION_GUEST;
	reg.flags = (wc ? KOSM_REGION_WRITE_COMBINED : 0u) |
		    (streams ? KOSM_REGION_STREAMS : 0u);
	if (!pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_REGION, &reg, sizeof(reg), &st)) {
		pvg_log("FAILED: kosm region guest (%llu bytes): status 0x%08lx",
			(unsigned long long)aligned, (unsigned long)st);
		return false;
	}
	if (!wait_region_ready(reg.region, reg.serial, &slot) || slot->status != KOSM_ERR_NONE) {
		struct ruxnwddm_escape_kosm_region_free rf;

		pvg_log("FAILED: kosm region %u host status %u",
			reg.region, slot ? slot->status : 999u);
		memset(&rf, 0, sizeof(rf));
		rf.region = reg.region;
		rf.serial = reg.serial;
		pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_REGION_FREE, &rf, sizeof(rf), NULL);
		return false;
	}
	if (region_out)
		*region_out = reg.region;
	if (serial_out)
		*serial_out = reg.serial;
	if (gpu_base_out)
		*gpu_base_out = slot->gpu_base;
	if (va_out)
		*va_out = (void *)(uintptr_t)reg.user_va;
	return true;
}

bool wm_kosm_region_import_surface(ULONG64 token, uint32_t pixel_format,
				   uint32_t *region_out, uint32_t *serial_out,
				   uint32_t *w_out, uint32_t *h_out, uint32_t *pitch_out)
{
	struct ruxnwddm_escape_kosm_region reg;
	const struct kosm_region_slot *slot = NULL;
	LONG st = 0;

	memset(&reg, 0, sizeof(reg));
	reg.kind = KOSM_REGION_SURFACE;
	reg.flags = KOSM_REGION_IMPORTED;
	reg.surface_format = pixel_format;
	reg.surface_token = token;
	if (!pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_REGION, &reg, sizeof(reg), &st)) {
		pvg_log("FAILED: kosm surface import token %016llx: status 0x%08lx",
			(unsigned long long)token, (unsigned long)st);
		return false;
	}
	if (!wait_region_ready(reg.region, reg.serial, &slot) || slot->status != KOSM_ERR_NONE) {
		struct ruxnwddm_escape_kosm_region_free rf;

		pvg_log("FAILED: kosm surface region %u host status %u",
			reg.region, slot ? slot->status : 999u);
		memset(&rf, 0, sizeof(rf));
		rf.region = reg.region;
		rf.serial = reg.serial;
		pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_REGION_FREE, &rf, sizeof(rf), NULL);
		return false;
	}
	*region_out = reg.region;
	*serial_out = reg.serial;
	*w_out = reg.width;
	*h_out = reg.height;
	*pitch_out = reg.pitch;
	return true;
}

static void queue_retire(const struct retire_item *it)
{
	if (retire_count == MOST_RETIRE) {
		if (next_commit_no)
			wm_kosm_wait_queue(next_commit_no, 10000000000ULL);
		wm_kosm_reap();
	}
	if (retire_count < MOST_RETIRE)
		retires[retire_count++] = *it;
}

void wm_kosm_region_free_deferred(uint32_t region, uint32_t serial, uint64_t after_commit)
{
	struct retire_item it = { .kind = RETIRE_REGION, .after_commit = after_commit,
				  .id = region, .serial = serial };

	if (!region)
		return;
	if (wm_kosm_completed() >= after_commit) {
		struct ruxnwddm_escape_kosm_region_free rf;

		memset(&rf, 0, sizeof(rf));
		rf.region = region;
		rf.serial = serial;
		pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_REGION_FREE, &rf, sizeof(rf), NULL);
		return;
	}
	queue_retire(&it);
}

void wm_kosm_defer_id_destroy(uint32_t id, uint64_t after_commit)
{
	struct retire_item it = { .kind = RETIRE_ID, .after_commit = after_commit, .id = id };

	if (!id)
		return;
	if (wm_kosm_completed() >= after_commit && !uncommitted_work_cbs) {
		uint32_t rec[2] = { KOSM_HDR(KOSM_OP_DESTROY, 2, 1), id };

		wm_kosm_ring_write(rec, sizeof(rec));
		wm_kosm_free_id(id);
		return;
	}
	queue_retire(&it);
}

static void slab_return_block(struct wm_kosm_slab *s, uint32_t offset, uint32_t length)
{
	unsigned i, pos;

	if (!s || !s->used || !length)
		return;
	for (pos = 0; pos < s->free_count && s->free[pos].offset < offset; pos++)
		;
	if (pos > 0 && s->free[pos - 1].offset + s->free[pos - 1].length == offset) {
		s->free[pos - 1].length += length;
		if (pos < s->free_count &&
		    s->free[pos - 1].offset + s->free[pos - 1].length == s->free[pos].offset) {
			s->free[pos - 1].length += s->free[pos].length;
			for (i = pos; i + 1 < s->free_count; i++)
				s->free[i] = s->free[i + 1];
			s->free_count--;
		}
		return;
	}
	if (pos < s->free_count && offset + length == s->free[pos].offset) {
		s->free[pos].offset = offset;
		s->free[pos].length += length;
		return;
	}
	if (s->free_count == MOST_FREE_BLOCKS)
		return;
	for (i = s->free_count; i > pos; i--)
		s->free[i] = s->free[i - 1];
	s->free[pos].offset = offset;
	s->free[pos].length = length;
	s->free_count++;
}

static unsigned count_slabs_kind(bool streams)
{
	unsigned n = 0;

	for (unsigned i = 0; i < MOST_SLABS; i++)
		if (slabs[i].used && slabs[i].streams == streams)
			n++;
	return n;
}

static void maybe_free_empty_slab(struct wm_kosm_slab *s)
{
	struct ruxnwddm_escape_kosm_region_free rf;

	if (!s || !s->used || s->free_count != 1 || s->free[0].offset != 0 ||
	    s->free[0].length != s->size)
		return;
	if (count_slabs_kind(s->streams) <= 1)
		return;
	memset(&rf, 0, sizeof(rf));
	rf.region = s->region_id;
	rf.serial = s->region_serial;
	pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_REGION_FREE, &rf, sizeof(rf), NULL);
	memset(s, 0, sizeof(*s));
}

void wm_kosm_reap(void)
{
	uint64_t done = wm_kosm_completed();
	unsigned keep = 0;

	for (unsigned i = 0; i < retire_count; i++) {
		struct retire_item it = retires[i];

		if (it.after_commit > done) {
			retires[keep++] = it;
			continue;
		}
		if (it.kind == RETIRE_ID) {
			uint32_t rec[2] = { KOSM_HDR(KOSM_OP_DESTROY, 2, 1), it.id };

			wm_kosm_ring_write(rec, sizeof(rec));
			wm_kosm_free_id(it.id);
		} else if (it.kind == RETIRE_SLAB_BLOCK) {
			slab_return_block(it.slab, it.offset, it.length);
			maybe_free_empty_slab(it.slab);
		} else if (it.kind == RETIRE_REGION) {
			struct ruxnwddm_escape_kosm_region_free rf;

			memset(&rf, 0, sizeof(rf));
			rf.region = it.id;
			rf.serial = it.serial;
			pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_REGION_FREE, &rf, sizeof(rf), NULL);
		}
	}
	retire_count = keep;
}

static struct wm_kosm_slab *new_slab(uint32_t bytes, bool streams)
{
	unsigned idx;
	struct wm_kosm_slab *s;

	for (idx = 0; idx < MOST_SLABS && slabs[idx].used; idx++)
		;
	if (idx == MOST_SLABS)
		return NULL;
	s = &slabs[idx];
	memset(s, 0, sizeof(*s));
	if (!wm_kosm_region_alloc_guest(bytes, false, streams, &s->region_id, &s->region_serial,
					&s->gpu_base, (void **)&s->va))
		return NULL;
	s->used = true;
	s->streams = streams;
	s->size = bytes;
	s->free_count = 1;
	s->free[0].offset = 0;
	s->free[0].length = bytes;
	return s;
}

static bool alloc_from_slab(bool streams, uint64_t size, uint64_t align, bool gpu64k,
			    struct wm_kosm_slab **slab_out, uint32_t *offset_out,
			    uint32_t *alloc_len_out)
{
	uint64_t need = align_up_u64(size ? size : 16, 16);
	uint64_t eff_align = gpu64k ? (align > 65536u ? align : 65536u) : (align ? align : 256u);

	for (int pass = 0; pass < 2; pass++) {
		for (unsigned si = 0; si < MOST_SLABS; si++) {
			struct wm_kosm_slab *s = &slabs[si];

			if (!s->used || s->streams != streams)
				continue;
			for (unsigned bi = 0; bi < s->free_count; bi++) {
				uint32_t bo = s->free[bi].offset;
				uint32_t bl = s->free[bi].length;
				uint64_t addr = s->gpu_base + bo;
				uint64_t aligned_addr = gpu64k ? align_up_u64(addr, eff_align) : 0;
				uint64_t start = gpu64k ? (aligned_addr - s->gpu_base)
							: align_up_u64(bo, eff_align);
				uint64_t end = start + need;

				if (start < bo || end > (uint64_t)bo + bl)
					continue;
				uint32_t rem_before = (uint32_t)(start - bo);
				uint32_t rem_after = (uint32_t)(((uint64_t)bo + bl) - end);

				if (rem_before && rem_after && s->free_count == MOST_FREE_BLOCKS)
					continue;
				for (unsigned j = bi; j + 1 < s->free_count; j++)
					s->free[j] = s->free[j + 1];
				s->free_count--;
				if (rem_before)
					slab_return_block(s, bo, rem_before);
				if (rem_after)
					slab_return_block(s, (uint32_t)end, rem_after);
				*slab_out = s;
				*offset_out = (uint32_t)start;
				*alloc_len_out = (uint32_t)need;
				return true;
			}
		}
		if (pass == 0)
			wm_kosm_reap();
	}
	struct wm_kosm_slab *ns = new_slab(streams ? STREAM_SLAB_BYTES : SLAB_BYTES, streams);

	if (!ns)
		return false;
	return alloc_from_slab(streams, size, align, gpu64k, slab_out, offset_out, alloc_len_out);
}

bool wm_kosm_shared_alloc(uint64_t size, uint64_t align, bool gpu64k,
			  struct wm_kosm_slab **slab_out, uint32_t *region_out,
			  uint32_t *offset_out, uint32_t *alloc_size_out,
			  uint64_t *gpu_out, void **va_out)
{
	struct wm_kosm_slab *s = NULL;
	uint32_t off = 0, len = 0;

	if (!alloc_from_slab(false, size, align, gpu64k, &s, &off, &len))
		return false;
	*slab_out = s;
	*region_out = s->region_id;
	*offset_out = off;
	*alloc_size_out = len;
	*gpu_out = s->gpu_base + off;
	*va_out = s->va + off;
	return true;
}

void wm_kosm_shared_free_deferred(struct wm_kosm_slab *slab, uint32_t offset, uint32_t alloc_size,
				  uint64_t after_commit)
{
	struct retire_item it = { .kind = RETIRE_SLAB_BLOCK, .after_commit = after_commit,
				  .slab = slab, .offset = offset, .length = alloc_size };

	if (!slab || !alloc_size)
		return;
	if (wm_kosm_completed() >= after_commit) {
		slab_return_block(slab, offset, alloc_size);
		return;
	}
	queue_retire(&it);
}

bool wm_kosm_stream_chunk_alloc(uint32_t *region_out, uint32_t *offset_out, uint32_t *cap_out,
				void **va_out)
{
	struct wm_kosm_slab *s = NULL;
	uint32_t off = 0, len = 0;

	if (!alloc_from_slab(true, STREAM_CHUNK_BYTES, KOSM_HOST_PAGE, false, &s, &off, &len))
		return false;
	*region_out = s->region_id;
	*offset_out = off;
	*cap_out = len;
	*va_out = s->va + off;
	return true;
}

void wm_kosm_stream_chunk_retire(uint32_t region, uint32_t offset, uint32_t cap,
				 uint64_t after_commit)
{
	for (unsigned i = 0; i < MOST_SLABS; i++) {
		if (slabs[i].used && slabs[i].region_id == region) {
			wm_kosm_shared_free_deferred(&slabs[i], offset, cap, after_commit);
			return;
		}
	}
}

bool wm_kosm_inline_alloc(uint32_t size, uint32_t *region_out, uint32_t *offset_out,
			  void **va_out, uint64_t commit_hint, struct wm_kosm_slab **slab_out,
			  uint32_t *alloc_len_out)
{
	struct wm_kosm_slab *s = NULL;
	uint32_t off = 0, len = 0;

	(void)commit_hint;
	if (!alloc_from_slab(false, size, 256, false, &s, &off, &len))
		return false;
	*slab_out = s;
	*region_out = s->region_id;
	*offset_out = off;
	*va_out = s->va + off;
	*alloc_len_out = len;
	return true;
}

void wm_kosm_inline_retire(struct wm_kosm_slab *slab, uint32_t offset, uint32_t alloc_len,
			   uint64_t after_commit)
{
	wm_kosm_shared_free_deferred(slab, offset, alloc_len, after_commit);
}

static bool wait_stage_consumed(uint64_t ring_pos)
{
	for (;;) {
		uint64_t c = __atomic_load_n(&hdr->consumed, __ATOMIC_ACQUIRE);

		if (c >= ring_pos)
			return true;
		wm_kosm_publish();
		struct ruxnwddm_escape_kosm_wait w;
		LONG st = 0;

		if (__atomic_load_n(&hdr->state, __ATOMIC_ACQUIRE) != KOSM_STATE_OK)
			return false;
		memset(&w, 0, sizeof(w));
		w.what = KOSM_WAIT_CONSUMED;
		w.value = ring_pos;
		w.timeout_ns = 1000000000LL;
		pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_WAIT, &w, sizeof(w), &st);
	}
}

bool wm_kosm_stage_blob(const void *bytes, uint32_t size, uint32_t *region_out, uint32_t *offset_out)
{
	uint32_t need = (uint32_t)align_up_u64(size, 64);

	if (!stage_region_id || need > STAGE_BYTES / 2)
		return false;
	while (stage_q_count) {
		struct stage_entry *e = &stage_q[stage_q_head];

		if (__atomic_load_n(&hdr->consumed, __ATOMIC_ACQUIRE) < e->ring_pos)
			break;
		stage_tail = e->end_off % STAGE_BYTES;
		stage_q_head = (stage_q_head + 1) % MOST_STAGE_RECS;
		stage_q_count--;
	}
	if (stage_head + need > STAGE_BYTES) {
		while (stage_q_count && stage_tail > stage_head) {
			struct stage_entry *e = &stage_q[stage_q_head];

			if (!wait_stage_consumed(e->ring_pos))
				return false;
			stage_tail = e->end_off % STAGE_BYTES;
			stage_q_head = (stage_q_head + 1) % MOST_STAGE_RECS;
			stage_q_count--;
		}
		stage_head = 0;
	}
	while (stage_q_count == MOST_STAGE_RECS ||
	       (stage_q_count && stage_tail >= stage_head && stage_head + need > stage_tail)) {
		struct stage_entry *e = &stage_q[stage_q_head];

		if (!wait_stage_consumed(e->ring_pos))
			return false;
		stage_tail = e->end_off % STAGE_BYTES;
		stage_q_head = (stage_q_head + 1) % MOST_STAGE_RECS;
		stage_q_count--;
	}
	memcpy(stage_va + stage_head, bytes, size);
	*region_out = stage_region_id;
	*offset_out = stage_head;
	unsigned idx = (stage_q_head + stage_q_count) % MOST_STAGE_RECS;

	stage_q[idx].end_off = stage_head + need;
	stage_q[idx].ring_pos = ring_head + 64; // past upcoming ring record
	stage_q_count++;
	stage_head += need;
	return true;
}

static bool create_arg_table(uint32_t *id_out)
{
	uint32_t id = wm_kosm_alloc_id(false);
	struct kosm_create_argument_table rec = {0};

	if (!id)
		return false;
	rec.hdr = KOSM_HDR(KOSM_OP_CREATE_ARGUMENT_TABLE,
			   KOSM_WORDS(struct kosm_create_argument_table), KOSM_ARG_MAX_TEXTURES);
	rec.id = id;
	rec.max_buffers = KOSM_ARG_MAX_BUFFERS;
	if (!wm_kosm_ring_write(&rec, sizeof(rec)))
		return false;
	*id_out = id;
	return true;
}

bool wm_kosm_try_open(void)
{
	struct ruxnwddm_escape_kosm_open esc = {0};
	LONG st = 0;

	if (connected)
		return true;
	esc.version = KOSM_VERSION;
	esc.queues = 1;
#ifdef _WIN64
	esc.ring_size = 262144u; esc.values_count = 262144u;
#else
	esc.ring_size = 131072u; esc.values_count = 65536u;
#endif
	esc.events_count = 2048u; esc.compl_count = 256u;
	if (!pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_OPEN, &esc, sizeof(esc), &st)) {
		pvg_log("kosm: OPEN failed (status 0x%08lx)", (unsigned long)st);
		return false;
	}
	if (esc.version < ((KOSM_VERSION_MAJOR << 16) | 4u) || !esc.block_va || !esc.device_va) {
		pvg_log("kosm: unusable context with negotiated version 0x%x", esc.version);
		return false;
	}
	hdr = (struct kosm_ctx_header *)(uintptr_t)esc.block_va;
	dp = (const struct kosm_device_page *)(uintptr_t)esc.device_va;
	doorbell = esc.doorbell_va ? (volatile uint32_t *)(uintptr_t)esc.doorbell_va : NULL;
	ring = (uint8_t *)hdr + hdr->ring_offset;
	ring_size = hdr->ring_size; ring_mask = ring_size - 1u;
	values = (struct kosm_value_slot *)((uint8_t *)hdr + hdr->values_offset);
	events = (volatile uint64_t *)((uint8_t *)hdr + hdr->events_offset);
	values_count = hdr->values_count; events_count = hdr->events_count;
	next_high_id = values_count;

	if (!create_arg_table(&vs_table_id) || !create_arg_table(&fs_table_id) ||
	    !create_arg_table(&cs_table_id) ||
	    !wm_kosm_region_alloc_guest(STAGE_BYTES, false, false, &stage_region_id,
					&stage_region_serial, NULL, (void **)&stage_va)) {
		pvg_log("FAILED: kosm initial table/staging setup");
		return false;
	}
	kosm_version = esc.version;
	if (kosm_version >= ((KOSM_VERSION_MAJOR << 16) | 10u)) {
		if ((dp->caps.features & KOSM_FEATURE_MESH) &&
		    (!create_arg_table(&os_table_id) || !create_arg_table(&ms_table_id))) {
			pvg_log("FAILED: kosm 1.10 object/mesh arg table setup");
			return false;
		}
		if (dp->caps.features & KOSM_FEATURE_TIMESTAMPS) {
			uint32_t fid = wm_kosm_alloc_id(false);
			struct kosm_create_sync sr = {0};
			sr.hdr = KOSM_HDR(KOSM_OP_CREATE_SYNC, KOSM_WORDS(sr), KOSM_SYNC_FENCE);
			sr.id = fid;
			if (fid && wm_kosm_ring_write(&sr, sizeof(sr)))
				resolve_fence_id = fid;
			else if (fid)
				wm_kosm_free_id(fid);
		}
	}
	wm_kosm_publish();
	connected = true;
	pvg_log("kosm: connected protocol %u.%u, ctx %u, device '%s', doorbell %s",
		esc.version >> 16, esc.version & 0xffffu, esc.ctx_index,
		dp->caps.name, doorbell ? "bar4" : "escape");
	return true;
}
