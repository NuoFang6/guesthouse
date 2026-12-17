// SPDX-License-Identifier: MIT
//
// Included by wm_kosm_heaps.inc. A placed buffer is a view of storage
// owned by its heap. Reuse just the Metal view and its GPU address. The
// guest still gets a new object with a new reference to the heap.
//
// All transitions run under winemetal's object lock. At most one tagged
// view at an offset is checked out. Both widths share a completion mark:
// a write through the shorter view also affects the longer one.

#define PLACED_COUNT 2048u
#define PLACED_UNIT 65536u

struct placed_view {
	uint32_t id, length;
	uint64_t options, gpu;
};

struct placed_slot {
	uint32_t heap, offset;
	uint64_t after;
	struct placed_view recent, older;
	bool active;
};

static struct placed_slot placed[PLACED_COUNT];
static unsigned placed_slots, placed_idle, placed_peak;
static bool placed_checked;
static uint64_t placed_lookups, placed_hits, placed_busy, placed_evictions, placed_reported;

static void placed_init(void)
{
	char mode[2];

	if (placed_checked)
		return;
	placed_checked = true;
	if (GetEnvironmentVariableA("RUXN_PLACED_BUFFERS", mode, sizeof(mode)) != 1)
		return;
	// Both modes have the same upper bound on retained host IDs.
	if (mode[0] == '1')
		placed_slots = PLACED_COUNT;
	else if (mode[0] == '2')
		placed_slots = PLACED_COUNT / 2;
}

static struct placed_slot *placed_at(uint32_t heap, uint32_t offset)
{
	return &placed[(heap * 2654435761u + offset / PLACED_UNIT) & (placed_slots - 1)];
}

static void placed_report(void)
{
	char line[224];

	if (placed_lookups == placed_reported)
		return;
	placed_reported = placed_lookups;
	snprintf(line, sizeof(line),
		 "placed_v2 widths=%u lookups=%llu hits=%llu busy=%llu evicted=%llu idle=%u peak=%u",
		 PLACED_COUNT / placed_slots, (unsigned long long)placed_lookups,
		 (unsigned long long)placed_hits, (unsigned long long)placed_busy,
		 (unsigned long long)placed_evictions, placed_idle, placed_peak);
	wm_umd_line(line);
}

static void placed_discard(uint32_t id, uint64_t after)
{
	if (!id)
		return;
	placed_idle--;
	placed_evictions++;
	wm_kosm_defer_id_destroy(id, after);
}

static void placed_forget(struct placed_slot *s)
{
	// An active ID still belongs to the guest object. Its final release
	// will retire it through the ordinary path once the tag is gone.
	if (!s->active)
		placed_discard(s->recent.id, s->after);
	placed_discard(s->older.id, s->active ? wm_kosm_destroy_commit_no() : s->after);
	*s = (struct placed_slot){0};
}

void wm_kosm_placed_flush(uint32_t heap_id)
{
	for (unsigned i = 0; i < placed_slots; ++i)
		if (placed[i].heap == heap_id)
			placed_forget(&placed[i]);
	placed_report();
}

// Called only when the normal allocator is out of low IDs. Return a
// completed idle ID directly, after its destroy command in ring order.
uint32_t wm_kosm_placed_reclaim(void)
{
	if (!placed_idle)
		return 0;
	uint64_t done = wm_kosm_completed();
	for (unsigned i = 0; i < placed_slots; ++i) {
		struct placed_slot *s = &placed[i];
		if (!s->recent.id || s->active || s->after > done)
			continue;
		struct placed_view *v = s->older.id ? &s->older : &s->recent;
		uint32_t rec[2] = { KOSM_HDR(KOSM_OP_DESTROY, 2, 1), v->id };
		if (!wm_kosm_ring_write(rec, sizeof(rec)))
			return 0;
		v->id = 0;
		placed_idle--;
		placed_evictions++;
		return rec[1];
	}
	return 0;
}

bool wm_kosm_placed_return(const struct wm_kosm_obj *k, uint64_t after)
{
	const struct object *heap = get(k->over, K_HEAP);
	if (!heap)
		return false;
	struct placed_slot *s = placed_at(heap->u.kosm.id, k->placed_offset);
	if (!s->active || s->recent.id != k->id)
		return false;
	if (after > wm_kosm_last_commit()) {
		// Still-recording work has no final submission number.
		placed_busy++;
		placed_forget(s);
		return false;
	}
	s->active = false;
	s->after = after;
	if (++placed_idle > placed_peak)
		placed_peak = placed_idle;
	return true;
}

static struct placed_slot *placed_lookup(uint32_t heap, uint64_t offset, uint64_t length,
					 uint64_t options, uint32_t *id, uint64_t *gpu)
{
	if (!placed_slots)
		return NULL;
	if (offset % PLACED_UNIT || !length || length > PLACED_UNIT) {
		// Only aligned single-slot views can be retained. Forget tags
		// overlapped by a larger or unaligned view of the same heap.
		uint64_t end = offset + (length ? length : 256);
		for (uint64_t at = offset - offset % PLACED_UNIT; at < end; at += PLACED_UNIT) {
			struct placed_slot *s = placed_at(heap, (uint32_t)at);
			if (s->heap == heap && s->offset == at)
				placed_forget(s);
		}
		return NULL;
	}

	struct placed_slot *s = placed_at(heap, (uint32_t)offset);
	placed_lookups++;
	if (!s->recent.id)
		return s;
	if (s->heap != heap || s->offset != offset || s->recent.options != options) {
		placed_forget(s);
		return s;
	}
	if (s->active || s->after > wm_kosm_completed()) {
		placed_busy++;
		placed_forget(s);
		return s;
	}
	if (s->recent.length != length) {
		if (!s->older.id || s->older.length != length)
			return s;
		struct placed_view swap = s->recent;
		s->recent = s->older;
		s->older = swap;
	}
	*id = s->recent.id;
	*gpu = s->recent.gpu;
	s->active = true;
	placed_idle--;
	placed_hits++;
	return s;
}

static void placed_tag(struct placed_slot *s, uint32_t heap, uint32_t offset, uint32_t length,
		       uint64_t options, uint32_t id, uint64_t gpu)
{
	if (!s->active) {
		if (placed_slots == PLACED_COUNT) {
			placed_discard(s->recent.id, s->after);
		} else {
			placed_discard(s->older.id, s->after);
			s->older = s->recent;
		}
		s->heap = heap;
		s->offset = offset;
		s->recent = (struct placed_view){id, length, options, gpu};
		s->active = true;
	}
	if (placed_lookups == 1 || !(placed_lookups % 1024))
		placed_report();
}
