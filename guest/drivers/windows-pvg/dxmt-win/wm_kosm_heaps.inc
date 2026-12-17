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

static bool create_host_buffer(uint32_t heap_id, uint64_t offset, uint64_t size,
			       uint32_t options, uint32_t *id_out, uint64_t *gpu_out)
{
	uint32_t id = wm_kosm_alloc_id(true);
	uint32_t ser = wm_kosm_next_serial();
	struct kosm_create_buffer r;
	uint64_t val = 0;
	uint32_t st = 0;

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
	if (!wm_kosm_ring_write(&r, sizeof(r)) || !wm_kosm_wait_value(id, ser, &val, &st) || st != 0) {
		wm_kosm_defer_id_destroy(id, wm_kosm_last_commit());
		return false;
	}
	*id_out = id;
	*gpu_out = val;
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
	if (size + pad > (1ull << 30))
		pad = (1ull << 30) - size;
	total = align_up(size + pad, 65536);
	if (total > (1ull << 30)) {
		wm_kosm_free_id(hid);
		return false;
	}
	if (!create_host_heap(hid, total, 2)) {
		wm_kosm_free_id(hid);
		return false;
	}
	if (!create_host_buffer(hid, 0, 256, 0, &probe_id, &raw_gpu)) {
		wm_kosm_defer_id_destroy(hid, wm_kosm_last_commit());
		return false;
	}
	wm_kosm_defer_id_destroy(probe_id, wm_kosm_last_commit());
	shift = align ? (align_up(raw_gpu, align) - raw_gpu) : 0;
	if (shift + size > total)
		shift = 0;
	*heap_id_out = hid;
	*total_out = total;
	*shift_out = shift;
	*gpu_out = raw_gpu + shift;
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
	if (s->free_count == MOST_PRIV_FREE)
		return;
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

	while (i < priv_retire_count) {
		if (priv_retires[i].after_commit > done) {
			i++;
			continue;
		}
		for (unsigned si = 0; si < MOST_PRIV_SLABS; si++) {
			struct priv_slab *s = &priv_slabs[si];

			if (s->used && s->heap_id == priv_retires[i].heap_id &&
			    priv_retires[i].offset >= s->base_shift) {
				priv_return_block(s, priv_retires[i].offset - s->base_shift,
						  priv_retires[i].length);
				break;
			}
		}
		priv_retires[i] = priv_retires[--priv_retire_count];
	}
}

void wm_kosm_priv_free_deferred(uint32_t heap_id, uint32_t offset, uint32_t len, uint64_t after_commit)
{
	if (!heap_id || !len)
		return;
	reap_priv_retires();
	if (priv_retire_count < MOST_PRIV_RETIRE) {
		priv_retires[priv_retire_count].heap_id = heap_id;
		priv_retires[priv_retire_count].offset = offset;
		priv_retires[priv_retire_count].length = len;
		priv_retires[priv_retire_count].after_commit = after_commit;
		priv_retire_count++;
	}
}

static bool alloc_private_aligned(uint64_t size, uint64_t align, uint32_t *heap_out,
				  uint64_t *offset_out, uint64_t *alloc_len_out)
{
	uint64_t need = align_up(size ? size : 256, 256);

	reap_priv_retires();

	for (unsigned si = 0; si < MOST_PRIV_SLABS; si++) {
		struct priv_slab *s = &priv_slabs[si];

		if (!s->used)
			continue;
		for (unsigned bi = 0; bi < s->free_count; bi++) {
			uint64_t bo = s->free[bi].offset;
			uint64_t bl = s->free[bi].length;
			uint64_t start = align_up(bo, align);
			uint64_t end = start + need;

			if (end > bo + bl)
				continue;
			uint64_t rem_before = start - bo;
			uint64_t rem_after = (bo + bl) - end;

			for (unsigned j = bi; j + 1 < s->free_count; j++)
				s->free[j] = s->free[j + 1];
			s->free_count--;
			if (rem_before)
				priv_return_block(s, bo, rem_before);
			if (rem_after)
				priv_return_block(s, end, rem_after);
			*heap_out = s->heap_id;
			*offset_out = s->base_shift + start;
			*alloc_len_out = need;
			return true;
		}
	}
	if (need > PRIV_SLAB_BYTES / 2)
		return false;
	for (unsigned si = 0; si < MOST_PRIV_SLABS; si++) {
		if (!priv_slabs[si].used) {
			struct priv_slab *s = &priv_slabs[si];
			uint64_t total = 0, shift = 0, gpu = 0;
			uint32_t hid = 0;

			if (!probe_heap_base(PRIV_SLAB_BYTES, 65536, &hid, &total, &shift, &gpu))
				return false;
			s->used = true;
			s->heap_id = hid;
			s->size = total - shift;
			s->base_shift = shift;
			s->base_gpu = gpu;
			s->free_count = 1;
			s->free[0].offset = 0;
			s->free[0].length = s->size;
			return alloc_private_aligned(need, align, heap_out, offset_out, alloc_len_out);
		}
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
