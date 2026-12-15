// SPDX-License-Identifier: MIT
//
// Included by wm_kosm.c for guest slab allocation and GPU retirement.

static void queue_retire(const struct retire_item *it)
{
	if (retire_count == MOST_RETIRE) {
		if (next_commit_no)
			wm_kosm_wait_queue(next_commit_no, 10000000000ULL);
		wm_kosm_reap();
	}
	if (retire_count < MOST_RETIRE) {
		if (it->after_commit < retire_earliest)
			retire_earliest = it->after_commit;
		retires[retire_count++] = *it;
	}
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
		if (slabs[i].used && slabs[i].size != HEAP_SLAB_BYTES && slabs[i].streams == streams)
			n++;
	return n;
}

static void maybe_free_empty_slab(struct wm_kosm_slab *s, bool trim)
{
	struct ruxnwddm_escape_kosm_region_free rf;

	if (!s || !s->used || s->free_count != 1 || s->free[0].offset != 0 ||
	    s->free[0].length != s->size)
		return;
	if (s->size == HEAP_SLAB_BYTES) {
		if (!trim) {
			s->empty_since = GetTickCount64() + 1; // Zero means in use.
			return;
		}
	} else if (count_slabs_kind(s->streams) <= 1) {
		return;
	}
	memset(&rf, 0, sizeof(rf));
	rf.region = s->region_id;
	rf.serial = s->region_serial;
	if (!pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_REGION_FREE, &rf, sizeof(rf), NULL) &&
	    s->size == HEAP_SLAB_BYTES)
		return;
	if (s->size == HEAP_SLAB_BYTES)
		heap_slabs--;
	memset(s, 0, sizeof(*s));
}

static bool heap_memory_low(void)
{
	MEMORYSTATUSEX mem = { .dwLength = sizeof(mem) };

	return !GlobalMemoryStatusEx(&mem) || mem.ullAvailPhys < (256ull << 20);
}

// Called under the object lock. Only fully retired heaps are eligible.
// Check pressure infrequently, even when no new allocations arrive.
static void trim_heap_slabs(void)
{
	uint64_t now = GetTickCount64();

	if (now < next_heap_check)
		return;
	next_heap_check = now + 250;
	bool pressure = heap_memory_low();

	for (unsigned i = 0; i < MOST_SLABS; i++) {
		struct wm_kosm_slab *s = &slabs[i];

		if (s->used && s->size == HEAP_SLAB_BYTES && s->empty_since &&
		    (pressure || now + 1 - s->empty_since >= HEAP_IDLE_MS))
			maybe_free_empty_slab(s, true);
	}
}

void wm_kosm_reap(void)
{
	uint64_t done = wm_kosm_completed();
	unsigned keep = 0;

	if (heap_slabs)
		trim_heap_slabs();
	// Retirements need not arrive in commit order. Until the earliest
	// one completes, every entry would simply be copied back in place.
	if (done < retire_earliest)
		return;
	retire_earliest = UINT64_MAX;
	for (unsigned i = 0; i < retire_count; i++) {
		uint64_t after = retires[i].after_commit;

		// A later command buffer may still reference the heap when the
		// first submission completes. Wait for all open work, then pin
		// the retirement to the last submission seen at that point.
		if (retires[i].pending_heap) {
			after = retires[i].after_commit = wm_kosm_destroy_commit_no();
			retires[i].pending_heap = uncommitted_work_cbs != 0;
		}
		if (after > done) {
			if (after < retire_earliest)
				retire_earliest = after;
			if (keep != i)
				retires[keep] = retires[i];
			keep++;
			continue;
		}
		struct retire_item it = retires[i];
		if (it.kind == RETIRE_ID) {
			uint32_t rec[2] = { KOSM_HDR(KOSM_OP_DESTROY, 2, 1), it.id };

			wm_kosm_ring_write(rec, sizeof(rec));
			wm_kosm_free_id(it.id);
		} else if (it.kind == RETIRE_SLAB_BLOCK) {
			slab_return_block(it.slab, it.offset, it.length);
			maybe_free_empty_slab(it.slab, false);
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
	if (bytes == HEAP_SLAB_BYTES)
		heap_slabs++;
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

	bool heap = !streams && gpu64k && align == (4u << 20);
	uint32_t bytes = heap ? HEAP_SLAB_BYTES : (streams ? STREAM_SLAB_BYTES : SLAB_BYTES);

	if (heap && need > bytes - eff_align + 1)
		return false;
	for (int pass = 0; pass < 2; pass++) {
		for (unsigned si = 0; si < MOST_SLABS; si++) {
			struct wm_kosm_slab *s = &slabs[si];

			if (!s->used || s->size != bytes || s->streams != streams)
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

				// Both remnants are inside this block, so they already
				// have their sorted position. Only move the tail when
				// the number of free blocks actually changes.
				struct slab_block *block = &s->free[bi];
				unsigned tail = s->free_count - bi - 1;

				if (rem_before && rem_after) {
					if (s->free_count == MOST_FREE_BLOCKS)
						continue;
					if (tail)
						memmove(block + 2, block + 1, tail * sizeof(*block));
					s->free_count++;
				} else if (!rem_before && !rem_after) {
					if (tail)
						memmove(block, block + 1, tail * sizeof(*block));
					s->free_count--;
				}
				if (rem_before) {
					block->length = rem_before;
					block++;
				}
				if (rem_after)
					*block = (struct slab_block){ (uint32_t)end, rem_after };
				s->empty_since = 0;
				*slab_out = s;
				*offset_out = (uint32_t)start;
				*alloc_len_out = (uint32_t)need;
				return true;
			}
		}
		if (pass == 0)
			wm_kosm_reap();
	}
	if (heap && (heap_slabs >= MOST_HEAP_SLABS || heap_memory_low()))
		return false;
	struct wm_kosm_slab *ns = new_slab(bytes, streams);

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
		if (slab->size == HEAP_SLAB_BYTES)
			maybe_free_empty_slab(slab, false);
		return;
	}
	it.pending_heap = slab->size == HEAP_SLAB_BYTES && uncommitted_work_cbs != 0;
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
