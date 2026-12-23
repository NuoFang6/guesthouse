// SPDX-License-Identifier: MIT
//
// Included by wm_kosm_res.c for heap allocation and buffer placement.

static bool create_host_heap(uint32_t id, uint64_t size, uint8_t storage_mode)
{
	struct kosm_create_heap r;

	memset(&r, 0, sizeof(r));
	r.hdr = KOSM_HDR(KOSM_OP_CREATE_HEAP, KOSM_WORDS(struct kosm_create_heap), 0);
	r.id = id;
	r.size = kosm_u64_make(size);
	r.storage_mode = storage_mode;
	return wm_kosm_ring_write(&r, sizeof(r));
}

// The caller owns any returned ID, even if the host reply fails. A slab
// can then retire the ID and its slice through the same reserved entry.
static bool try_create_host_buffer(uint32_t heap_id, uint64_t offset, uint64_t size,
				   uint32_t options, uint32_t *id_out, uint64_t *gpu_out)
{
	uint32_t id = wm_kosm_alloc_id(true);
	uint32_t ser = wm_kosm_next_serial();
	struct kosm_create_buffer r;
	uint64_t val = 0;
	uint32_t st = 0;

	*id_out = 0;
	if (!id)
		return false;
	memset(&r, 0, sizeof(r));
	r.hdr = KOSM_HDR(KOSM_OP_CREATE_BUFFER, KOSM_WORDS(struct kosm_create_buffer), 0);
	r.id = id;
	r.serial = ser;
	r.heap_id = heap_id;
	r.offset = kosm_u64_make(offset);
	r.size = kosm_u64_make(size);
	r.options = options;
	if (!wm_kosm_ring_write(&r, sizeof(r))) {
		wm_kosm_free_id(id);
		return false;
	}
	*id_out = id;
	if (!wm_kosm_wait_value(id, ser, &val, &st) || st != 0)
		return false;
	*gpu_out = val;
	return true;
}

static bool create_host_buffer(uint32_t heap_id, uint64_t offset, uint64_t size,
			       uint32_t options, uint32_t *id_out, uint64_t *gpu_out)
{
	uint32_t id;

	if (!try_create_host_buffer(heap_id, offset, size, options, &id, gpu_out)) {
		if (id)
			wm_kosm_defer_id_destroy(id, wm_kosm_last_commit());
		return false;
	}
	*id_out = id;
	return true;
}

static bool probe_heap_base(uint64_t size, uint64_t align, uint32_t *heap_id_out,
			    uint64_t *total_out, uint64_t *shift_out, uint64_t *gpu_out)
{
	uint32_t hid = wm_kosm_alloc_id(false);
	uint32_t probe_id = 0;
	uint64_t pad = align;
	uint64_t total, raw_gpu = 0, shift;

	if (!hid)
		return false;
	if (size > (1ull << 30)) {
		wm_kosm_free_id(hid);
		return false;
	}
	if (pad > (1ull << 30) - size)
		pad = (1ull << 30) - size;
	total = align_up(size + pad, 65536);
	if (!create_host_heap(hid, total, 2)) {
		wm_kosm_free_id(hid);
		return false;
	}
	if (!create_host_buffer(hid, 0, 256, 0, &probe_id, &raw_gpu)) {
		wm_kosm_defer_id_destroy(hid, wm_kosm_last_commit());
		return false;
	}
	wm_kosm_defer_id_destroy(probe_id, wm_kosm_last_commit());
	shift = align ? (-raw_gpu & (align - 1)) : 0;
	if (shift > total - size)
		shift = 0;
	if (raw_gpu > UINT64_MAX - shift) {
		wm_kosm_defer_id_destroy(hid, wm_kosm_last_commit());
		return false;
	}
	*heap_id_out = hid;
	*total_out = total;
	*shift_out = shift;
	*gpu_out = raw_gpu + shift;
	return true;
}

// Reserve before handing out a slice. Every outstanding slice (including
// those awaiting completion) may need a retire entry. With n outstanding
// slices there can be at most n + 1 free ranges. Neither table needs to
// grow on release or reap, even before the next commit is submitted.
static bool priv_reserve_retire(void)
{
	if (priv_outstanding < priv_retire_cap)
		return true;
	unsigned cap = priv_retire_cap ? 2 * priv_retire_cap : 1024;
	struct priv_retire *items = realloc(priv_retires, cap * sizeof(*items));

	if (!items)
		return false;
	priv_retires = items;
	priv_retire_cap = cap;
	return true;
}

static bool priv_reserve_free(struct priv_slab *s)
{
	if (s->outstanding + 2 <= s->free_cap)
		return true;
	unsigned cap = s->free_cap ? 2 * s->free_cap : 64;
	struct priv_block *blocks = realloc(s->free, cap * sizeof(*blocks));

	if (!blocks)
		return false;
	s->free = blocks;
	s->free_cap = cap;
	return true;
}

static void priv_return_block(struct priv_slab *s, uint64_t offset, uint64_t length)
{
	unsigned pos, i;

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
	for (i = s->free_count; i > pos; i--)
		s->free[i] = s->free[i - 1];
	s->free[pos].offset = offset;
	s->free[pos].length = length;
	s->free_count++;
}

static void reap_priv_retires(void)
{
	uint64_t done = wm_kosm_completed();
	unsigned i = 0;

	// The last open command buffer may have been discarded without a
	// submission. Refresh its provisional deadline even in that case.
	if (done < priv_earliest && (!priv_pending_work || wm_kosm_has_uncommitted_work()))
		return;
	priv_earliest = UINT64_MAX;
	priv_pending_work = false;
	while (i < priv_retire_count) {
		struct priv_retire *r = &priv_retires[i];

		// The first submission need not be the last user of this slice.
		if (r->pending_work) {
			r->after_commit = wm_kosm_destroy_commit_no();
			r->pending_work = wm_kosm_has_uncommitted_work();
			priv_pending_work |= r->pending_work;
		}
		if (r->pending_work || r->after_commit > done) {
			if (r->after_commit < priv_earliest)
				priv_earliest = r->after_commit;
			i++;
			continue;
		}
		if (r->buf_id)
			wm_kosm_destroy_id_now(r->buf_id);
		priv_return_block(r->slab, r->offset, r->length);
		r->slab->outstanding--;
		priv_outstanding--;
		*r = priv_retires[--priv_retire_count];
	}
}

void wm_kosm_priv_free_deferred(uint32_t heap_id, uint32_t offset, uint32_t len,
				uint32_t buf_id, uint64_t after_commit)
{
	if (!heap_id || !len)
		return;
	for (unsigned si = 0; si < MOST_PRIV_SLABS; si++) {
		struct priv_slab *s = &priv_slabs[si];

		if (!s->used || s->heap_id != heap_id)
			continue;
		if (offset < s->base_shift || (uint64_t)offset + len > s->base_shift + s->size ||
		    priv_retire_count >= priv_outstanding) {
			pvg_log("FAILED: invalid private slab return heap=%u offset=%u size=%u", heap_id, offset, len);
			return;
		}
		struct priv_retire *r = &priv_retires[priv_retire_count++];

		*r = (struct priv_retire){
			.slab = s, .offset = (uint32_t)(offset - s->base_shift), .length = len,
			.buf_id = buf_id, .pending_work = wm_kosm_has_uncommitted_work(),
			.after_commit = after_commit,
		};
		priv_pending_work |= r->pending_work;
		if (after_commit < priv_earliest)
			priv_earliest = after_commit;
		reap_priv_retires();
		return;
	}
	pvg_log("FAILED: unknown private slab %u", heap_id);
}

static bool alloc_private_aligned(uint64_t size, uint64_t align, uint32_t *heap_out,
				  uint64_t *offset_out, uint64_t *alloc_len_out)
{
	// Bound both alignments and all additions before rounding or scanning.
	if (size > PRIV_SLAB_BYTES / 2 || (align != 256 && align != 65536))
		return false;
	uint64_t need = align_up(size ? size : 256, 256);

	reap_priv_retires();
	if (!priv_reserve_retire()) {
		// The object lock also serializes submission. Only wait briefly
		// for submitted work, then fall back to a dedicated buffer on OOM.
		if (priv_retire_count && !wm_kosm_has_uncommitted_work() &&
		    priv_earliest <= wm_kosm_last_commit())
			wm_kosm_wait_queue(priv_earliest, 10000000ULL);
		reap_priv_retires();
		if (!priv_reserve_retire())
			return false;
	}

	for (unsigned si = 0; si < MOST_PRIV_SLABS; si++) {
		struct priv_slab *s = &priv_slabs[si];

		if (!s->used) {
			uint64_t total = 0, shift = 0, gpu = 0;
			uint32_t hid = 0;

			if (!priv_reserve_free(s) ||
			    !probe_heap_base(PRIV_SLAB_BYTES, 65536, &hid, &total, &shift, &gpu))
				return false;
			s->used = true;
			s->heap_id = hid;
			s->size = total - shift;
			s->base_shift = shift;
			s->base_gpu = gpu;
			s->free_count = 1;
			s->free[0] = (struct priv_block){ 0, s->size };
		}
		for (unsigned bi = 0; bi < s->free_count; bi++) {
			uint64_t bo = s->free[bi].offset;
			uint64_t bl = s->free[bi].length;
			uint64_t start = align_up(bo, align);
			uint64_t end = start + need;

			if (end > bo + bl)
				continue;
			if (!priv_reserve_free(s))
				return false;
			uint64_t rem_before = start - bo;
			uint64_t rem_after = (bo + bl) - end;

			// A 256-byte allocation normally just advances the front.
			if (rem_before) {
				s->free[bi].length = rem_before;
				if (rem_after)
					priv_return_block(s, end, rem_after);
			} else if (rem_after) {
				s->free[bi] = (struct priv_block){ end, rem_after };
			} else {
				s->free_count--;
				memmove(&s->free[bi], &s->free[bi + 1],
					(s->free_count - bi) * sizeof(*s->free));
			}
			s->outstanding++;
			priv_outstanding++;
			*heap_out = s->heap_id;
			*offset_out = s->base_shift + start;
			*alloc_len_out = need;
			return true;
		}
	}
	static bool reported;

	if (!reported) {
		pvg_log("kosm: all %u private slabs in use, falling back to dedicated buffers", MOST_PRIV_SLABS);
		reported = true;
	}
	return false;
}

struct WMTSizeAndAlign wm_kosm_heap_buf_size_align(uint64_t length, enum WMTResourceOptions options)
{
	struct WMTSizeAndAlign sa;
	uint64_t aligned = align_up(length ? length : 256, 256);

	sa.size = aligned > 0xffffffffULL ? 0xffffffffu : (uint32_t)aligned;
	sa.align = (options & WMTResourceRuxnGpuAddress64K) ? 65536u : 4096u;
	return sa;
}

struct WMTSizeAndAlign wm_kosm_heap_tex_size_align(struct WMTTextureInfo *info)
{
	struct WMTSizeAndAlign sa = { 65536u, 65536u };
	uint32_t bpp, bc, levels, slices, d, total = 0;

	if (!info)
		return sa;
	bc = wm_kosm_bc_bytes(info->pixel_format);
	bpp = wm_kosm_bpp(info->pixel_format);
	if (!bc && !bpp)
		return sa;
	levels = info->mipmap_level_count ? info->mipmap_level_count : 1;
	slices = tex_slices_of(info);
	d = (info->type == WMTTextureType3D && info->depth) ? info->depth : 1;
	for (uint32_t l = 0; l < levels; l++) {
		uint32_t lw = (info->width >> l) ? (info->width >> l) : 1;
		uint32_t lh = (info->height >> l) ? (info->height >> l) : 1;
		uint32_t ld = (d >> l) ? (d >> l) : 1;
		uint64_t lbytes;

		if (bc) {
			uint64_t bx = (lw + 3) / 4;
			uint64_t by = (lh + 3) / 4;
			lbytes = bx * by * bc * ld;
		} else {
			lbytes = (uint64_t)lw * lh * ld * bpp;
		}
		if (info->sample_count > 1)
			lbytes *= info->sample_count;
		lbytes = align_up(lbytes, 16384);
		if (total + lbytes * slices > 0xffffffffULL) {
			sa.size = 0xffffffffu;
			return sa;
		}
		total += (uint32_t)(lbytes * slices);
	}
	total = (uint32_t)align_up(total + 65536u, 65536u);
	sa.size = total;
	sa.align = 65536u;
	return sa;
}

#include "wm_kosm_placed.inc"

obj_handle_t wm_kosm_new_heap(const struct WMTHeapInfo *info)
{
	bool is_priv = (info->options & 0xf0) == WMTResourceStorageModePrivate;
	uint64_t size = info->size ? info->size : KOSM_HOST_PAGE;
	obj_handle_t h;
	struct wm_kosm_obj *k;

	if (is_priv) {
		uint64_t req_align = size >= (4ull << 20) ? (4ull << 20) : (64ull << 10);
		uint32_t hid = 0;
		uint64_t total = 0, shift = 0, gpu = 0;

		placed_init();
		if (!probe_heap_base(size, req_align, &hid, &total, &shift, &gpu)) {
			pvg_log("FAILED: kosm newHeap private %llu", (unsigned long long)size);
			return 0;
		}
		h = new_object(K_HEAP);
		if (!h) {
			wm_kosm_defer_id_destroy(hid, wm_kosm_last_commit());
			return 0;
		}
		k = &objects[h].u.kosm;
		k->subkind = WK_HEAP;
		k->id = hid;
		k->owns_id = true;
		k->is_private = true;
		k->size = size;
		k->heap_shift = shift;
		k->gpu_address = gpu;
		return h;
	}
	uint32_t reg = 0, ser = 0;
	uint64_t gpu = 0;
	void *va = NULL;
	uint64_t req_align = (size >= (4ull << 20) && size <= (252ull << 20)) ? (4ull << 20) : 65536u;
	uint64_t aligned = align_up(size + (size + req_align <= (256ull << 20) ? req_align : 0), KOSM_HOST_PAGE);

#ifdef _WIN64
	// Readback workloads create many equal heaps together. Preserve the
	// same GPU alignment, zeroing and heap-relative offsets as the
	// dedicated path. The heap owns the slice until its last buffer dies.
	char pool[2];
	if (size >= (4ull << 20) && size <= (8ull << 20) &&
	    GetEnvironmentVariableA("RUXN_HEAP_POOL", pool, sizeof(pool)) == 1 && pool[0] == '1') {
		struct wm_kosm_slab *slab;
		uint32_t off, len;

		if (wm_kosm_shared_alloc(size, req_align, true, &slab, &reg, &off, &len, &gpu, &va)) {
			h = new_object(K_HEAP);
			if (!h) {
				wm_kosm_shared_free_deferred(slab, off, len, 0);
				return 0;
			}
			memset(va, 0, (size_t)size);
			k = &objects[h].u.kosm;
			k->subkind = WK_HEAP;
			k->region_id = reg;
			k->slab = slab;
			k->slab_offset = off;
			k->slab_alloc_size = len;
			k->size = size;
			k->heap_shift = off;
			k->gpu_address = gpu;
			k->cpu_va = va;
			return h;
		}
	}
#endif
	if (!wm_kosm_region_alloc_guest(aligned, false, false, &reg, &ser, &gpu, &va)) {
		aligned = align_up(size + 65536u, KOSM_HOST_PAGE);
		if (req_align <= 65536u || !wm_kosm_region_alloc_guest(aligned, false, false, &reg, &ser, &gpu, &va)) {
			pvg_log("FAILED: kosm newHeap shared %llu", (unsigned long long)size);
			return 0;
		}
		req_align = 65536u;
	}
	uint64_t shift = align_up(gpu, req_align) - gpu;
	shift = (shift + size <= aligned) ? shift : 0;

	memset((uint8_t *)va + shift, 0, (size_t)size);
	h = new_object(K_HEAP);
	if (!h) {
		wm_kosm_region_free_deferred(reg, ser, wm_kosm_last_commit());
		return 0;
	}
	k = &objects[h].u.kosm;
	k->subkind = WK_HEAP;
	k->is_private = false;
	k->region_id = reg;
	k->region_serial = ser;
	k->own_region = true;
	k->size = size;
	k->heap_shift = shift;
	k->gpu_address = gpu + shift;
	k->cpu_va = (uint8_t *)va + shift;
	return h;
}

obj_handle_t wm_kosm_heap_new_buffer(obj_handle_t heap_h, struct WMTBufferInfo *info, uint64_t offset)
{
	struct object *heap = get(heap_h, K_HEAP);
	struct wm_kosm_obj *hk, *k;
	obj_handle_t h;

	if (!heap || heap->u.kosm.subkind != WK_HEAP)
		return 0;
	hk = &heap->u.kosm;
	if (offset > hk->size || info->length > hk->size - offset) {
		pvg_log("FAILED: kosm heap newBuffer out of range");
		return 0;
	}
	if (hk->is_private) {
		uint32_t bid = 0;
		uint64_t gpu = 0;

		struct placed_slot *slot = placed_lookup(hk->id, offset, info->length,
							info->options, &bid, &gpu);
		if (!bid && !create_host_buffer(hk->id, hk->heap_shift + offset,
						info->length ? info->length : 256, 0, &bid, &gpu))
			return 0;
		h = new_object(K_BUFFER);
		if (!h) {
			if (slot && slot->active)
				placed_forget(slot);
			wm_kosm_defer_id_destroy(bid, wm_kosm_last_commit());
			return 0;
		}
		k = &objects[h].u.kosm;
		k->subkind = WK_BUFFER;
		k->id = bid;
		k->owns_id = true;
		k->is_private = true;
		k->size = info->length;
		k->gpu_address = gpu;
		k->over = heap_h;
		if (slot) {
			hk->placed_views = k->placed_views = true;
			k->placed_offset = (uint32_t)offset;
			placed_tag(slot, hk->id, k->placed_offset, (uint32_t)info->length,
				   info->options, bid, gpu);
		}
		objects[heap_h].references++;
		WMT_MEMPTR_SET(info->memory, NULL);
		info->gpu_address = gpu;
		return h;
	}
	h = new_object(K_BUFFER);
	if (!h)
		return 0;
	k = &objects[h].u.kosm;
	k->subkind = WK_BUFFER;
	k->is_private = false;
	k->region_id = hk->region_id;
	k->slab_offset = (uint32_t)(hk->heap_shift + offset);
	k->size = info->length;
	k->gpu_address = hk->gpu_address + offset;
	k->cpu_va = (uint8_t *)hk->cpu_va + offset;
	k->over = heap_h;
	objects[heap_h].references++;
	WMT_MEMPTR_SET(info->memory, k->cpu_va);
	info->gpu_address = k->gpu_address;
	return h;
}
