// SPDX-License-Identifier: MIT
//
// Kosmodrom resource, state, shader, pipeline, and sync implementation
// for winemetal.dll (Protocol 1.4).

#include "wm_internal.h"
#include "wm_kosm.h"
#include "kosm_records.h"

#define PRIV_SLAB_BYTES		(16u << 20)
#define MOST_PRIV_SLABS		128u
#define MOST_PRIV_FREE		512u
#define MOST_PRIV_RETIRE	1024u

struct priv_block {
	uint64_t offset;
	uint64_t length;
};

struct priv_slab {
	bool used;
	uint32_t heap_id;
	uint64_t size;
	uint64_t base_gpu;
	uint64_t base_shift;
	struct priv_block free[MOST_PRIV_FREE];
	unsigned free_count;
};

struct priv_retire {
	uint32_t heap_id;
	uint32_t offset;
	uint32_t length;
	uint64_t after_commit;
};

static struct priv_slab priv_slabs[MOST_PRIV_SLABS];
static struct priv_retire priv_retires[MOST_PRIV_RETIRE];
static unsigned priv_retire_count;

static ULONG64 align_up(ULONG64 v, ULONG64 a)
{
	return (v + a - 1) & ~(a - 1);
}

uint32_t wm_kosm_bpp(uint32_t fmt)
{
	switch (fmt & 0xfffu) {
	case WMTPixelFormatA8Unorm: case WMTPixelFormatR8Unorm: case WMTPixelFormatR8Unorm_sRGB:
	case WMTPixelFormatR8Snorm: case WMTPixelFormatR8Uint: case WMTPixelFormatR8Sint:
	case WMTPixelFormatStencil8:
		return 1;
	case WMTPixelFormatR16Unorm: case WMTPixelFormatR16Snorm: case WMTPixelFormatR16Uint:
	case WMTPixelFormatR16Sint: case WMTPixelFormatR16Float: case WMTPixelFormatRG8Unorm:
	case WMTPixelFormatRG8Unorm_sRGB: case WMTPixelFormatRG8Snorm: case WMTPixelFormatRG8Uint:
	case WMTPixelFormatRG8Sint: case WMTPixelFormatB5G6R5Unorm: case WMTPixelFormatA1BGR5Unorm:
	case WMTPixelFormatABGR4Unorm: case WMTPixelFormatBGR5A1Unorm: case WMTPixelFormatDepth16Unorm:
		return 2;
	case WMTPixelFormatR32Uint: case WMTPixelFormatR32Sint: case WMTPixelFormatR32Float:
	case WMTPixelFormatRG16Unorm: case WMTPixelFormatRG16Snorm: case WMTPixelFormatRG16Uint:
	case WMTPixelFormatRG16Sint: case WMTPixelFormatRG16Float: case WMTPixelFormatRGBA8Unorm:
	case WMTPixelFormatRGBA8Unorm_sRGB: case WMTPixelFormatRGBA8Snorm: case WMTPixelFormatRGBA8Uint:
	case WMTPixelFormatRGBA8Sint: case WMTPixelFormatBGRA8Unorm: case WMTPixelFormatBGRA8Unorm_sRGB:
	case WMTPixelFormatRGB10A2Unorm: case WMTPixelFormatRGB10A2Uint: case WMTPixelFormatRG11B10Float:
	case WMTPixelFormatRGB9E5Float: case WMTPixelFormatBGR10A2Unorm: case WMTPixelFormatDepth32Float:
		return 4;
	case WMTPixelFormatRG32Uint: case WMTPixelFormatRG32Sint: case WMTPixelFormatRG32Float:
	case WMTPixelFormatRGBA16Unorm: case WMTPixelFormatRGBA16Snorm: case WMTPixelFormatRGBA16Uint:
	case WMTPixelFormatRGBA16Sint: case WMTPixelFormatRGBA16Float:
	case WMTPixelFormatDepth32Float_Stencil8: case WMTPixelFormatX32_Stencil8:
		return 8;
	case WMTPixelFormatRGBA32Uint: case WMTPixelFormatRGBA32Sint: case WMTPixelFormatRGBA32Float:
		return 16;
	default:
		return 0;
	}
}

uint32_t wm_kosm_bc_bytes(uint32_t fmt)
{
	switch (fmt & 0xfffu) {
	case WMTPixelFormatBC1_RGBA: case WMTPixelFormatBC1_RGBA_sRGB:
	case WMTPixelFormatBC4_RUnorm: case WMTPixelFormatBC4_RSnorm:
		return 8;
	case WMTPixelFormatBC2_RGBA: case WMTPixelFormatBC2_RGBA_sRGB:
	case WMTPixelFormatBC3_RGBA: case WMTPixelFormatBC3_RGBA_sRGB:
	case WMTPixelFormatBC5_RGUnorm: case WMTPixelFormatBC5_RGSnorm:
	case WMTPixelFormatBC6H_RGBFloat: case WMTPixelFormatBC6H_RGBUfloat:
	case WMTPixelFormatBC7_RGBAUnorm: case WMTPixelFormatBC7_RGBAUnorm_sRGB:
		return 16;
	default:
		return 0;
	}
}

static uint32_t max_mips_for(uint32_t w, uint32_t h, uint32_t d)
{
	uint32_t m = w > h ? w : h;
	uint32_t l = 1;

	if (d > m)
		m = d;
	while (m > 1) {
		m >>= 1;
		l++;
	}
	return l;
}

static uint32_t tex_slices_of(const struct WMTTextureInfo *info)
{
	uint32_t len = info->array_length ? info->array_length : 1;

	switch (info->type) {
	case WMTTextureTypeCube:
		return 6;
	case WMTTextureTypeCubeArray:
		return len * 6;
	case WMTTextureType1DArray:
	case WMTTextureType2DArray:
	case WMTTextureType2DMultisampleArray:
		return len;
	default:
		return 1;
	}
}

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

		if (!create_host_buffer(hk->id, hk->heap_shift + offset,
					info->length ? info->length : 256, 0, &bid, &gpu))
			return 0;
		h = new_object(K_BUFFER);
		if (!h) {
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

static bool send_create_texture(uint32_t id, const struct WMTTextureInfo *info,
				uint32_t region, uint32_t offset, uint32_t width,
				uint32_t height, uint8_t flags, uint32_t linear_stride,
				uint64_t *res_id_out, uint32_t *levels_out)
{
	uint32_t ser = wm_kosm_next_serial();
	struct kosm_create_texture rec;
	uint32_t depth = (info->type == WMTTextureType3D && info->depth) ? info->depth : 1;
	uint32_t layers = 1;
	uint32_t levels = info->mipmap_level_count ? info->mipmap_level_count : 1;
	uint32_t max_l = max_mips_for(width, height, depth);
	uint32_t fmt = wm_base_format(info->pixel_format);
	uint32_t usage = info->usage & 0x37u;
	uint64_t val = 0;
	uint32_t st = 0;

	if (levels > max_l)
		levels = max_l;
	if (info->type == WMTTextureType1DArray || info->type == WMTTextureType2DArray ||
	    info->type == WMTTextureTypeCubeArray || info->type == WMTTextureType2DMultisampleArray)
		layers = info->array_length ? info->array_length : 1;
	if ((usage & WMTTextureUsageShaderAtomic) &&
	    fmt != WMTPixelFormatR32Uint && fmt != WMTPixelFormatR32Sint && fmt != WMTPixelFormatRG32Uint)
		usage &= ~WMTTextureUsageShaderAtomic;

	memset(&rec, 0, sizeof(rec));
	rec.hdr = KOSM_HDR(KOSM_OP_CREATE_TEXTURE, KOSM_WORDS(struct kosm_create_texture), 0);
	rec.id = id;
	rec.serial = ser;
	rec.memory.region = region;
	rec.memory.offset = offset;
	rec.width = width;
	rec.height = height;
	rec.depth = depth;
	rec.layers = layers;
	rec.pixel_format = (uint16_t)fmt;
	rec.type = (uint8_t)info->type;
	rec.samples = info->sample_count ? (uint8_t)info->sample_count : 1;
	rec.levels = (uint8_t)levels;
	rec.flags = flags;
	rec.usage = usage;
	rec.linear_stride = linear_stride;
	if (!wm_kosm_ring_write(&rec, sizeof(rec)) ||
	    !wm_kosm_wait_value(id, ser, &val, &st) || st != 0)
		return false;
	*res_id_out = val;
	if (levels_out)
		*levels_out = levels;
	return true;
}

obj_handle_t wm_kosm_heap_new_texture(obj_handle_t heap_h, struct WMTTextureInfo *info, uint64_t offset)
{
	struct object *heap = get(heap_h, K_HEAP);
	uint32_t tid = wm_kosm_alloc_id(true);
	uint64_t res_id = 0;
	uint32_t levels = 1;
	obj_handle_t h;

	(void)offset;

	if (!heap || heap->u.kosm.subkind != WK_HEAP || !tid) {
		if (tid)
			wm_kosm_free_id(tid);
		return 0;
	}
	if (!send_create_texture(tid, info, KOSM_REGION_PRIVATE, 0,
				 info->width, info->height,
				 KOSM_TEXTURE_OPTIMIZED, 0,
				 &res_id, &levels)) {
		wm_kosm_defer_id_destroy(tid, wm_kosm_last_commit());
		return 0;
	}
	h = new_object(K_TEXTURE);
	if (!h) {
		wm_kosm_defer_id_destroy(tid, wm_kosm_last_commit());
		return 0;
	}
	struct wm_kosm_obj *k = &objects[h].u.kosm;

	k->subkind = WK_TEXTURE;
	k->id = tid;
	k->owns_id = true;
	k->tex_info = *info;
	k->tex_info.pixel_format = wm_base_format(info->pixel_format);
	k->tex_levels = levels;
	k->resource_id = res_id;
	info->gpu_resource_id = res_id;
	return h;
}

obj_handle_t wm_kosm_new_buffer(struct WMTBufferInfo *info, bool visibility_next)
{
	bool want_priv = !visibility_next && (info->options & 0xf0) == WMTResourceStorageModePrivate;
	bool gpu64k = (info->options & WMTResourceRuxnGpuAddress64K) != 0;
	obj_handle_t h;
	struct wm_kosm_obj *k;

	if (info->memory.ptr)
		return 0;
	if (want_priv) {
		uint32_t bid = 0, hid = 0;
		uint64_t gpu = 0, hoff = 0, alen = 0;
		uint64_t need = info->length ? info->length : 256;

		if (gpu64k && alloc_private_aligned(need, 65536, &hid, &hoff, &alen)) {
			if (!create_host_buffer(hid, hoff, need, 0, &bid, &gpu))
				return 0;
		} else if (gpu64k) {
			uint64_t total = 0, shift = 0, hgpu = 0;

			if (!probe_heap_base(need, 65536, &hid, &total, &shift, &hgpu))
				return 0;
			if (!create_host_buffer(hid, shift, need, 0, &bid, &gpu)) {
				wm_kosm_defer_id_destroy(hid, wm_kosm_last_commit());
				return 0;
			}
			// Buffer owns hid; track as dedicated heap via slab_offset=0, region_id=hid?
			// Simpler: create buffer standalone if 64K isn't needed or store helper_lib_id = hid.
		} else {
			if (!create_host_buffer(0, 0, need, 0, &bid, &gpu))
				return 0;
			hid = 0;
		}
		h = new_object(K_BUFFER);
		if (!h) {
			wm_kosm_defer_id_destroy(bid, wm_kosm_last_commit());
			if (hid && !alen)
				wm_kosm_defer_id_destroy(hid, wm_kosm_last_commit());
			return 0;
		}
		k = &objects[h].u.kosm;
		k->subkind = WK_BUFFER;
		k->id = bid;
		k->owns_id = true;
		k->is_private = true;
		k->size = info->length;
		k->gpu_address = gpu;
		k->fresh = (alen == 0);
		if (hid && alen) {
			k->region_id = hid;
			k->slab_offset = (uint32_t)hoff;
			k->slab_alloc_size = (uint32_t)alen;
		} else if (hid && !alen) {
			k->helper_lib_id = hid;
		}
		WMT_MEMPTR_SET(info->memory, NULL);
		info->gpu_address = gpu;
		return h;
	}
	uint32_t reg = 0, ser = 0, off = 0, alloc_sz = 0;
	uint64_t gpu = 0;
	void *va = NULL;
	struct wm_kosm_slab *slab = NULL;
	bool own_reg = false;
	uint64_t need = info->length ? info->length : 16;

	// A render pass binds the whole visibility region. Keep its result
	// window at offset zero and other allocations outside that window.
	if (!visibility_next && need <= (4u << 20) &&
	    wm_kosm_shared_alloc(need, 256, gpu64k, &slab, &reg, &off, &alloc_sz, &gpu, &va)) {
		if (gpu64k)
			memset(va, 0, (size_t)need);
	} else {
		uint64_t extra = gpu64k ? 65536u : 0u;
		if (!wm_kosm_region_alloc_guest(need + extra, false, false, &reg, &ser, &gpu, &va))
			return 0;
		if (gpu64k) {
			uint64_t shift = align_up(gpu, 65536u) - gpu;
			off = (uint32_t)shift;
			gpu += shift;
			va = (uint8_t *)va + shift;
			memset(va, 0, (size_t)need);
		}
		own_reg = true;
	}
	h = new_object(K_BUFFER);
	if (!h) {
		if (own_reg)
			wm_kosm_region_free_deferred(reg, ser, wm_kosm_last_commit());
		else
			wm_kosm_shared_free_deferred(slab, off, alloc_sz, wm_kosm_last_commit());
		return 0;
	}
	k = &objects[h].u.kosm;
	k->subkind = WK_BUFFER;
	k->is_private = false;
	k->slab = slab;
	k->slab_offset = off;
	k->slab_alloc_size = alloc_sz;
	k->region_id = reg;
	k->region_serial = ser;
	k->own_region = own_reg;
	k->size = info->length;
	k->gpu_address = gpu;
	k->cpu_va = va;
	k->fresh = true;
	WMT_MEMPTR_SET(info->memory, va);
	info->gpu_address = gpu;
	return h;
}

void wm_kosm_buffer_did_modify(obj_handle_t buffer)
{
	struct object *b = get(buffer, K_BUFFER);

	if (b)
		b->u.kosm.fresh = false;
}

void wm_kosm_buffer_update_contents(obj_handle_t buffer, uint64_t offset,
				    struct WMTConstMemoryPointer data, uint64_t length)
{
	struct object *b = get(buffer, K_BUFFER);

	if (!b || !b->u.kosm.cpu_va || offset + length > b->u.kosm.size)
		return;
	memcpy((uint8_t *)b->u.kosm.cpu_va + offset, data.ptr, (size_t)length);
	b->u.kosm.fresh = false;
}

obj_handle_t wm_kosm_new_texture(struct WMTTextureInfo *info)
{
	uint32_t tid = wm_kosm_alloc_id(true);
	uint64_t res_id = 0;
	uint32_t levels = 1;
	obj_handle_t h;

	if (!tid)
		return 0;
	if (wm_surface_wanted(info)) {
		ULONG sh = 0;
		ULONG64 token = 0;
		uint32_t reg = 0, ser = 0, sw = 0, shh = 0, spitch = 0;

		if (!wm_surface_acquire(info, &sh, &token) ||
		    !wm_kosm_region_import_surface(token, wm_base_format(info->pixel_format),
						   &reg, &ser, &sw, &shh, &spitch)) {
			if (sh)
				wm_surface_release(sh);
			wm_kosm_free_id(tid);
			return 0;
		}
		(void)sw;
		(void)shh;
		(void)spitch;
		if (!send_create_texture(tid, info, reg, 0, info->width, info->height, 0, 0, &res_id, &levels)) {
			wm_kosm_defer_id_destroy(tid, wm_kosm_last_commit());
			wm_kosm_region_free_deferred(reg, ser, wm_kosm_last_commit());
			wm_surface_release(sh);
			return 0;
		}
		h = new_object(K_TEXTURE);
		if (!h) {
			wm_kosm_defer_id_destroy(tid, wm_kosm_last_commit());
			wm_kosm_region_free_deferred(reg, ser, wm_kosm_last_commit());
			wm_surface_release(sh);
			return 0;
		}
		struct wm_kosm_obj *k = &objects[h].u.kosm;

		k->subkind = WK_TEXTURE;
		k->id = tid;
		k->owns_id = true;
		k->is_surface = true;
		k->surf_handle = sh;
		k->region_id = reg;
		k->region_serial = ser;
		k->tex_info = *info;
		k->tex_info.pixel_format = wm_base_format(info->pixel_format);
		k->tex_levels = 1;
		k->resource_id = res_id;
		info->gpu_resource_id = res_id;
		return h;
	}
	if (!send_create_texture(tid, info, KOSM_REGION_PRIVATE, 0, info->width, info->height,
				 KOSM_TEXTURE_OPTIMIZED, 0, &res_id, &levels)) {
		wm_kosm_defer_id_destroy(tid, wm_kosm_last_commit());
		return 0;
	}
	h = new_object(K_TEXTURE);
	if (!h) {
		wm_kosm_defer_id_destroy(tid, wm_kosm_last_commit());
		return 0;
	}
	struct wm_kosm_obj *k = &objects[h].u.kosm;

	k->subkind = WK_TEXTURE;
	k->id = tid;
	k->owns_id = true;
	k->tex_info = *info;
	k->tex_info.pixel_format = wm_base_format(info->pixel_format);
	k->tex_levels = levels;
	k->resource_id = res_id;
	info->gpu_resource_id = res_id;
	return h;
}

obj_handle_t wm_kosm_buffer_new_texture(obj_handle_t buffer, struct WMTTextureInfo *info,
					uint64_t offset, uint64_t bytes_per_row)
{
	struct object *b = get(buffer, K_BUFFER);
	uint32_t tid = wm_kosm_alloc_id(true);
	uint32_t reg, off, stride;
	uint64_t res_id = 0;
	uint32_t levels = 1;
	uint32_t bpp = wm_kosm_bpp(info->pixel_format);
	obj_handle_t h;

	if (!b || !info || !tid) {
		if (tid)
			wm_kosm_free_id(tid);
		return 0;
	}
	stride = bytes_per_row ? (uint32_t)bytes_per_row : (info->width * (bpp ? bpp : 4u));
	if (b->u.kosm.is_private) {
		reg = KOSM_REF_BUFFER_BIT | b->u.kosm.id;
		off = (uint32_t)offset;
	} else {
		reg = b->u.kosm.region_id;
		off = (uint32_t)(b->u.kosm.slab_offset + offset);
	}
	if (!send_create_texture(tid, info, reg, off, info->width,
				 info->height ? info->height : 1, KOSM_TEXTURE_LINEAR,
				 stride, &res_id, &levels)) {
		wm_kosm_defer_id_destroy(tid, wm_kosm_last_commit());
		return 0;
	}
	h = new_object(K_TEXTURE);
	if (!h) {
		wm_kosm_defer_id_destroy(tid, wm_kosm_last_commit());
		return 0;
	}
	struct wm_kosm_obj *k = &objects[h].u.kosm;

	k->subkind = WK_TEXTURE;
	k->id = tid;
	k->owns_id = true;
	k->is_view = true;
	k->over = buffer;
	objects[buffer].references++;
	k->tex_info = *info;
	k->tex_info.pixel_format = wm_base_format(info->pixel_format);
	k->tex_levels = 1;
	k->resource_id = res_id;
	info->gpu_resource_id = res_id;
	return h;
}

static uint32_t wmt_type_to_vk_view(enum WMTTextureType t)
{
	switch (t) {
	case WMTTextureType1D: return 0;
	case WMTTextureType1DArray: return 4;
	case WMTTextureType2D:
	case WMTTextureType2DMultisample: return 1;
	case WMTTextureType2DArray:
	case WMTTextureType2DMultisampleArray: return 5;
	case WMTTextureTypeCube: return 3;
	case WMTTextureTypeCubeArray: return 6;
	case WMTTextureType3D: return 2;
	default: return 1;
	}
}

static uint8_t wmt_to_pipe_swizzle(uint8_t s)
{
	// WMTTextureSwizzle: 0 Zero, 1 One, 2 Red, 3 Green, 4 Blue, 5 Alpha
	// pipe_swizzle:      0 X,    1 Y,   2 Z,   3 W,     4 0,    5 1
	return (uint8_t)((s + 4u) % 6u);
}

obj_handle_t wm_kosm_new_texture_view(obj_handle_t texture, enum WMTPixelFormat format,
				      enum WMTTextureType texture_type, uint16_t level_start,
				      uint16_t level_count, uint16_t slice_start, uint16_t slice_count,
				      struct WMTTextureSwizzleChannels swizzle,
				      uint64_t *out_gpu_resource_id)
{
	struct object *t = get(texture, K_TEXTURE);
	uint32_t base_fmt = format & 0xfffu;
	uint32_t sw_bits = (format >> 12) & 0xfffu;
	uint8_t ch[4] = { swizzle.r, swizzle.g, swizzle.b, swizzle.a };
	bool has_swizzle = false;
	obj_handle_t h;

	if (!t || t->u.kosm.subkind != WK_TEXTURE)
		return 0;
	if (sw_bits) {
		uint8_t fmt_ch[4] = {
			(uint8_t)((((sw_bits >> 9) & 7u) + 2u) % 6u),
			(uint8_t)((((sw_bits >> 6) & 7u) + 3u) % 6u),
			(uint8_t)((((sw_bits >> 3) & 7u) + 4u) % 6u),
			(uint8_t)(((sw_bits & 7u) + 5u) % 6u),
		};
		for (int i = 0; i < 4; i++) {
			uint8_t s = ch[i];
			ch[i] = (s >= WMTTextureSwizzleRed && s <= WMTTextureSwizzleAlpha) ? fmt_ch[s - 2] : s;
		}
	}
	if (ch[0] != WMTTextureSwizzleRed || ch[1] != WMTTextureSwizzleGreen ||
	    ch[2] != WMTTextureSwizzleBlue || ch[3] != WMTTextureSwizzleAlpha)
		has_swizzle = true;
	if (level_start >= t->u.kosm.tex_levels)
		return 0;
	if (level_start + level_count > t->u.kosm.tex_levels)
		level_count = (uint16_t)(t->u.kosm.tex_levels - level_start);
	if (!has_swizzle && base_fmt == t->u.kosm.tex_info.pixel_format &&
	    texture_type == t->u.kosm.tex_info.type && level_start == 0 &&
	    level_count == t->u.kosm.tex_levels && slice_start == 0 &&
	    slice_count == tex_slices_of(&t->u.kosm.tex_info)) {
		h = new_object(K_TEXTURE);
		if (!h)
			return 0;
		objects[h].u.kosm = t->u.kosm;
		objects[h].u.kosm.owns_id = false;
		objects[h].u.kosm.is_view = true;
		objects[h].u.kosm.is_surface = false;
		objects[h].u.kosm.surf_handle = 0;
		objects[h].u.kosm.region_id = 0;
		objects[h].u.kosm.over = texture;
		objects[texture].references++;
		if (out_gpu_resource_id)
			*out_gpu_resource_id = t->u.kosm.resource_id;
		return h;
	}
	uint32_t vid = wm_kosm_alloc_id(true);
	uint32_t ser = wm_kosm_next_serial();
	struct kosm_create_view r;
	uint64_t val = 0;
	uint32_t st = 0;

	if (!vid)
		return 0;
	memset(&r, 0, sizeof(r));
	r.hdr = KOSM_HDR(KOSM_OP_CREATE_VIEW, KOSM_WORDS(struct kosm_create_view), 0);
	r.id = vid;
	r.serial = ser;
	r.texture = t->u.kosm.id;
	r.view_type = wmt_type_to_vk_view(texture_type);
	r.pixel_format = (uint16_t)base_fmt;
	r.samples = t->u.kosm.tex_info.sample_count ? (uint8_t)t->u.kosm.tex_info.sample_count : 1;
	r.flags = has_swizzle ? KOSM_VIEW_SWIZZLE : 0;
	r.base_level = (uint8_t)level_start;
	r.num_levels = (uint8_t)level_count;
	r.base_layer = slice_start;
	r.num_layers = slice_count;
	for (int i = 0; i < 4; i++)
		r.swizzle[i] = wmt_to_pipe_swizzle(ch[i]);
	if (!wm_kosm_ring_write(&r, sizeof(r)) ||
	    !wm_kosm_wait_value(vid, ser, &val, &st) || st != 0) {
		wm_kosm_defer_id_destroy(vid, wm_kosm_last_commit());
		return 0;
	}
	h = new_object(K_TEXTURE);
	if (!h) {
		wm_kosm_defer_id_destroy(vid, wm_kosm_last_commit());
		return 0;
	}
	struct wm_kosm_obj *k = &objects[h].u.kosm;

	k->subkind = WK_TEXTURE;
	k->id = vid;
	k->owns_id = true;
	k->is_view = true;
	k->over = texture;
	objects[texture].references++;
	k->tex_info = t->u.kosm.tex_info;
	k->tex_info.type = texture_type;
	k->tex_info.pixel_format = base_fmt;
	k->tex_info.width = (t->u.kosm.tex_info.width >> level_start) ? (t->u.kosm.tex_info.width >> level_start) : 1;
	k->tex_info.height = (t->u.kosm.tex_info.height >> level_start) ? (t->u.kosm.tex_info.height >> level_start) : 1;
	k->tex_info.mipmap_level_count = level_count;
	k->tex_info.array_length = texture_type == WMTTextureTypeCubeArray ? slice_count / 6 : slice_count;
	k->tex_levels = level_count;
	k->resource_id = val;
	if (out_gpu_resource_id)
		*out_gpu_resource_id = val;
	return h;
}

