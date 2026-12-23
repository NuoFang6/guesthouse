// SPDX-License-Identifier: MIT
//
// Kosmodrom BAR 4 transport for winemetal.dll: context open, ring/doorbell,
// waits, guest slabs, staging ring, and reaping.

#include "wm_internal.h"
#include "wm_kosm.h"
#include "ruxnwddm_escape.h"
#include "wm_kosm_open.h"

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
// Separate large, aligned heaps from small buffer and stream traffic.
// Four 8 MiB slices plus room for aligning the region's GPU address.
#define HEAP_SLAB_BYTES		(36u << 20)
#define MOST_HEAP_SLABS		8u
#define HEAP_IDLE_MS		3000u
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
	uint64_t empty_since;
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
	bool pending_heap;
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

static uint32_t next_event_slot;

static struct wm_kosm_slab slabs[MOST_SLABS];
static struct retire_item retires[MOST_RETIRE];
static unsigned heap_slabs;
static uint64_t next_heap_check;
static unsigned retire_count;
static uint64_t retire_earliest = UINT64_MAX;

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

bool wm_kosm_has_uncommitted_work(void)
{
	return uncommitted_work_cbs != 0;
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

void wm_kosm_destroy_id_now(uint32_t id)
{
	uint32_t rec[2] = { KOSM_HDR(KOSM_OP_DESTROY, 2, 1), id };

	wm_kosm_ring_write(rec, sizeof(rec));
	wm_kosm_free_id(id);
}

#include "wm_kosm_slabs.inc"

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
	struct ruxnwddm_escape_kosm_open esc;

	if (connected)
		return true;
	if (!wm_open_context(&esc))
		return false;
	wm_open_log_line("KOSM_OPEN ok ctx=%u version=0x%x values=%u block=%u ring=%u",
		      esc.ctx_index, esc.version, esc.values_count, esc.block_size, esc.ring_size);
	if (esc.version < ((KOSM_VERSION_MAJOR << 16) | 4u) || !esc.block_va || !esc.device_va) {
		wm_open_log_line("KOSM_OPEN unusable ctx=%u block_mapped=%d device_mapped=%d",
			      esc.ctx_index, !!esc.block_va, !!esc.device_va);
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
	wm_kosm_ids_init(values_count);

	if (!create_arg_table(&vs_table_id) || !create_arg_table(&fs_table_id) ||
	    !create_arg_table(&cs_table_id)) {
		pvg_log("FAILED: kosm ctx %u initial argument tables", esc.ctx_index);
		return false;
	}
	if (!wm_kosm_region_alloc_guest(STAGE_BYTES, false, false, &stage_region_id,
					&stage_region_serial, NULL, (void **)&stage_va)) {
		pvg_log("FAILED: kosm ctx %u initial staging", esc.ctx_index);
		return false;
	}
	kosm_version = esc.version;
	if (kosm_version >= ((KOSM_VERSION_MAJOR << 16) | 10u)) {
		if ((dp->caps.features & KOSM_FEATURE_MESH) &&
		    (!create_arg_table(&os_table_id) || !create_arg_table(&ms_table_id))) {
			pvg_log("FAILED: kosm ctx %u object/mesh arg table setup", esc.ctx_index);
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
