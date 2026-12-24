// SPDX-License-Identifier: MIT
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "../../guest/drivers/windows-pvg/ruxnwddm/vdec_mux.h"
#include "../../guest/drivers/windows-pvg/ruxnwddm/kosm_dxva.h"

struct host {
	uint32_t serial, count;
	int old, wrong, reject, large, prefix, av1_missing;
	uint32_t reject_10bit, ignore_10bit, bogus_10bit;
	uint32_t open_w, open_h;
	int open_10bit;
	struct vdec_msg_hdr reply;
	struct vdec_surface_meta meta;
	int protected, grant, surface, copied, reads, freed, stale, full;
	enum video_copy result;
};

static int simulate(void *ctx, int write, void *data, uint32_t n)
{
	struct host *h = ctx;
	struct vdec_msg_hdr *r = &h->reply;
	if (write && r->cmd == VDEC_CMD_DECODE) {
		assert(n == r->payload_len);
		if (h->full) {
			r->cmd = VDEC_RSP_ERR;
			r->extra = VDEC_ERR_BACKPRESSURE;
			r->payload_len = 0;
		} else if (h->surface) {
			uint32_t w = h->open_w ? h->open_w : 32;
			uint32_t ht = h->open_h ? h->open_h : 16;
			uint32_t bpc = h->open_10bit ? 2u : 1u;
			r->cmd = VDEC_RSP_SURFACE;
			r->extra = VIDEO_SURFACE_BASE;
			r->w = w;
			r->h = ht;
			r->payload_len = sizeof(h->meta);
			h->meta = (struct vdec_surface_meta){
				.frame_id = h->meta.frame_id + !h->stale, .surface_handle = r->extra,
				.pts = ((uint64_t)r->pts_hi << 32) | r->pts_lo,
				.fourcc = h->open_10bit ? VDEC_FOURCC_P010 : VDEC_FOURCC_NV12,
				.flags = h->open_10bit ? 2u : 0u,
				.width = w, .height = ht, .crop_w = w, .crop_h = ht,
				.y_stride = w * bpc, .uv_stride = ((w + 1u) & ~1u) * bpc, .iosurface_id = 12,
			};
		} else if (!h->count || h->reject) {
			r->cmd = VDEC_RSP_ERR;
			r->extra = h->count ? 3 : 2;
			r->payload_len = 0;
		} else {
			r->cmd = VDEC_RSP_FRAME;
			r->w = h->large ? (h->open_w ? h->open_w * 2 : 64) : (h->open_w ? h->open_w : 32);
			r->h = h->open_h ? h->open_h : 16;
			r->payload_len = video_bytes(r->w, r->h, h->open_10bit);
			r->pts_lo += h->wrong;
		}
	} else if (write) {
		assert(!r->cmd && n == sizeof(*r));
		memcpy(r, data, n);
		if (r->cmd == VDEC_CMD_OPEN) {
			int ask_10 = (r->session_id & VDEC_OPEN_10BIT) != 0;
			h->surface = (r->session_id & VDEC_OPEN_IOSURFACE) && h->grant;
			if ((h->av1_missing && r->extra == VDEC_CODEC_AV1) ||
			    (ask_10 && (h->reject_10bit & VIDEO_BIT(r->extra)))) {
				r->cmd = VDEC_RSP_ERR;
				r->session_id = 0;
				return 1;
			}
			uint32_t feat = 0;
			if (r->session_id & VDEC_OPEN_RESET) {
				assert(!h->count);
				feat |= h->old ? 0 : VDEC_FEAT_RESET;
			}
			if (h->surface) feat |= VDEC_FEAT_IOSURFACE;
			if ((ask_10 && !(h->ignore_10bit & VIDEO_BIT(r->extra))) || h->bogus_10bit)
				feat |= VDEC_FEAT_10BIT;
			h->open_10bit = (feat & VDEC_FEAT_10BIT) != 0;
			h->open_w = r->w;
			h->open_h = r->h;
			r->extra = feat;
			r->session_id = ++h->serial;
			h->count++;
			r->cmd = VDEC_RSP_OK;
		} else if (r->cmd == VDEC_CMD_CLOSE) {
			if (!h->count) {
				r->cmd = VDEC_RSP_ERR;
				r->extra = 2;
				return 1;
			}
			h->count--;
			r->cmd = VDEC_RSP_DONE;
		} else if (r->cmd == VDEC_CMD_FREE_SURFACE) {
			assert(r->extra == h->meta.surface_handle && h->copied + h->reads + 1 >= h->freed);
			h->freed++;
			r->cmd = VDEC_RSP_DONE;
		} else if (r->cmd == VDEC_CMD_READ_SURFACE) {
			assert(r->extra == h->meta.surface_handle);
			h->reads++;
			r->cmd = VDEC_RSP_FRAME;
			r->w = h->meta.width;
			r->h = h->meta.height;
			r->pts_lo = (uint32_t)h->meta.pts;
			r->pts_hi = h->meta.pts >> 32;
			r->payload_len = video_bytes(r->w, r->h, h->open_10bit);
		} else assert(r->cmd == VDEC_CMD_DECODE);
	} else if (r->cmd == VDEC_RSP_SURFACE && n == sizeof(h->meta)) {
		memcpy(data, &h->meta, n);
		r->cmd = VDEC_RSP_DONE;
		r->payload_len = 0;
	} else if (r->cmd == VDEC_RSP_FRAME && n == r->payload_len) {
		assert((data == NULL) == (h->large || h->wrong));
		if (data) memset(data, r->session_id, n);
		r->cmd = VDEC_RSP_DONE;
		r->payload_len = 0;
	} else {
		assert(n == sizeof(*r) && r->cmd);
		memcpy(data, r, n);
		if (r->cmd != VDEC_RSP_FRAME && r->cmd != VDEC_RSP_SURFACE) r->cmd = 0;
	}
	return 1;
}

static uint32_t receive(void *ctx, const uint8_t **data)
{
	static uint8_t bytes[128];
	struct host *h = ctx;
	*data = bytes;
	if (h->prefix == 2) {
		// Simulate a previous owner, then an ACK split across reads.
		memset(bytes, 0x7f, sizeof(bytes));
		memcpy(bytes + sizeof(bytes) - 7, &h->reply, 7);
		h->prefix--;
		return sizeof(bytes);
	}
	if (h->prefix) {
		memcpy(bytes, (uint8_t *)&h->reply + 7, sizeof(h->reply) - 7);
		h->prefix--;
		h->reply.cmd = 0;
		return sizeof(h->reply) - 7;
	}
	assert(simulate(ctx, 0, bytes, sizeof(h->reply)));
	return sizeof(h->reply);
}

static void *allocate(uint32_t n) { return malloc(n); }

static int protected_import(void *io) { return ((struct host *)io)->protected; }

static enum video_copy copy(void *io, const struct video_target *target, const struct vdec_surface_meta *meta)
{
	struct host *h = io;
	assert(h->protected && h->grant && target->address[0] == 128 && target->address[1] == 2048);
	assert(meta->surface_handle == h->meta.surface_handle && h->reply.cmd == 0);
	if (h->result == VIDEO_COPIED) h->copied++;
	return h->result;
}

static void test_surface_metadata(void)
{
	struct video_session s = { .width = 32, .height = 16, .frame_id = 17, .surface = 1 };
	struct vdec_msg_hdr r = { .w = 31, .h = 15, .extra = VIDEO_SURFACE_BASE + VIDEO_SURFACE_SLOTS - 1 };
	struct vdec_surface_meta v = { .frame_id = 18, .pts = 44, .iosurface_id = 7, .surface_handle = r.extra,
		.width = 31, .height = 15, .fourcc = VDEC_FOURCC_NV12, .flags = 1,
		.crop_w = 31, .crop_h = 15, .y_stride = 31, .uv_stride = 32 };
	assert(video_surface_valid(&s, &r, &v, 44));
	assert(!video_surface_valid(&s, &r, &v, 45));
	for (int i = 0; i < 10; ++i) {
		struct vdec_surface_meta bad = v;
		switch (i) {
		case 0: bad.uv_stride--; break;
		case 1: bad.y_stride = UINT32_MAX; break;
		case 2: bad.flags = 2; break;
		case 3: bad.fourcc = VDEC_FOURCC_P010; break;
		case 4: bad.frame_id = s.frame_id; break;
		case 5: bad.crop_h++; break;
		case 6: bad.iosurface_id = 0; break;
		case 7: bad.surface_handle--; break;
		case 8: bad.reserved = 1; break;
		case 9: bad.status = 1; break;
		}
		assert(!video_surface_valid(&s, &r, &bad, 44));
	}
	v.surface_handle = ++r.extra;
	assert(!video_surface_valid(&s, &r, &v, 44));
	v.surface_handle = r.extra = VIDEO_SURFACE_BASE - 1;
	assert(!video_surface_valid(&s, &r, &v, 44));

	// 10-bit session requires P010 fourcc, bit 1 in flags, and doubled strides.
	struct video_session s10 = { .width = 32, .height = 16, .frame_id = 17, .surface = 1, .ten_bit = 1 };
	r.extra = VIDEO_SURFACE_BASE;
	struct vdec_surface_meta v10 = { .frame_id = 18, .pts = 44, .iosurface_id = 7, .surface_handle = r.extra,
		.width = 31, .height = 15, .fourcc = VDEC_FOURCC_P010, .flags = 2,
		.crop_w = 31, .crop_h = 15, .y_stride = 62, .uv_stride = 64 };
	assert(video_surface_valid(&s10, &r, &v10, 44));
	v10.flags = 3; // full-range + 10-bit
	assert(video_surface_valid(&s10, &r, &v10, 44));
	for (int i = 0; i < 6; ++i) {
		struct vdec_surface_meta bad = v10;
		switch (i) {
		case 0: bad.fourcc = VDEC_FOURCC_NV12; break;
		case 1: bad.flags = 0; break;
		case 2: bad.flags = 1; break;
		case 3: bad.flags = 6; break;
		case 4: bad.y_stride = 61; break;
		case 5: bad.uv_stride = 63; break;
		}
		assert(!video_surface_valid(&s10, &r, &bad, 44));
	}
}

static void test_import(void)
{
	struct host h = {0};
	struct video_mux m = { .io = &h, .transfer = simulate, .receive = receive, .alloc = allocate, .release = free,
			       .protected_import = protected_import, .copy = copy };
	int device = 0, process = 0, other = 0;
	struct video_request open = { .op = VIDEO_OPEN, .codec = VDEC_CODEC_AV1, .width = 32, .height = 16,
				     .offset = VIDEO_GPU };
	struct video_target planes = { .address = {128, 2048}, .pitch = {32, 32} };
	uint8_t bytes[1536] = {0};
	assert(KOSM_DXVA_VERSION == 0x33585644u);
	assert(sizeof(struct kosm_dxva_import) == 80);
	assert(kosm_dxva_fits(1024, 512, 32, 32, 16, 0, KOSM_DXVA_NV12));
	assert(kosm_dxva_fits(1u << 22, 256, 16384, 64, 32, 0, KOSM_DXVA_NV12));
	assert(!kosm_dxva_fits(1u << 22, 256, 16388, 64, 32, 0, KOSM_DXVA_NV12));
	assert(kosm_dxva_fits(1u << 22, 256, 32768, 64, 32, 1, KOSM_DXVA_NV12));
	assert(!kosm_dxva_fits(1u << 22, 256, 32772, 64, 32, 1, KOSM_DXVA_NV12));
	assert(!kosm_dxva_fits(1u << 22, 256, 65536, 64, 32, 1, KOSM_DXVA_NV12));
	assert(!kosm_dxva_fits(1023, 512, 32, 32, 16, 0, KOSM_DXVA_NV12));
	assert(!kosm_dxva_fits(1024, UINT32_MAX, UINT32_MAX, 32, 16, 0, KOSM_DXVA_NV12));
	assert(!kosm_dxva_fits(1024, 0, 32, 33, 15, 1, KOSM_DXVA_NV12));
	// P010 rows are twice as wide; Metal texel limits are 16384 R16 / RG16 samples.
	assert(!kosm_dxva_fits(2048, 0, 60, 32, 16, 0, KOSM_DXVA_P010));
	assert(kosm_dxva_fits(2048, 512, 64, 32, 16, 0, KOSM_DXVA_P010));
	assert(!kosm_dxva_fits(2048, 512, 64, 33, 15, 1, KOSM_DXVA_P010));
	assert(kosm_dxva_fits(2048, 512, 68, 33, 15, 1, KOSM_DXVA_P010));
	assert(kosm_dxva_fits(1u << 23, 256, 32768, 64, 32, 0, KOSM_DXVA_P010));
	assert(!kosm_dxva_fits(1u << 23, 256, 32772, 64, 32, 0, KOSM_DXVA_P010));
	assert(kosm_dxva_fits(1u << 23, 256, 65536, 64, 32, 1, KOSM_DXVA_P010));
	assert(!kosm_dxva_fits(1u << 23, 256, 65540, 64, 32, 1, KOSM_DXVA_P010));
	assert(kosm_dxva_fits(128ull << 20, 0, 16384, 8192, 4352, 0, KOSM_DXVA_P010));
	assert(kosm_dxva_fits(128ull << 20, 0, 16384, 8192, 4352, 1, KOSM_DXVA_P010));
	assert(!kosm_dxva_fits(2048, 0, 64, 32, 16, 0, 2));
	assert(!kosm_dxva_fits(2048, 0, 64, 32, 16, 2, KOSM_DXVA_P010));

	assert(video_probe(&m) == VIDEO_OK);
	// Old graphics host, old decoder, then both supporting the copy.
	for (int i = 0; i < 3; i++) {
		h.protected = i != 0;
		h.grant = i != 1;
		assert(video_call(&m, &device, &process, &open, NULL, 0) == VIDEO_OK);
		assert(open.total == (i == 2 ? VIDEO_GPU : 0));
		if (i < 2) assert(video_exit(&m, &device) == VIDEO_OK);
	}
	struct video_request target = { .op = VIDEO_TARGET, .token = open.token };
	assert(video_call(&m, &device, &other, &target, (void *)&planes, sizeof(planes)) == VIDEO_INVALID);
	assert(video_call(&m, &other, &process, &target, (void *)&planes, sizeof(planes)) == VIDEO_INVALID);
	assert(video_call(&m, &device, &process, &target, (void *)&planes, sizeof(planes)-1) == VIDEO_INVALID);
	for (int i = 0; i < 4; ++i) {
		struct video_request q = { .op = VIDEO_PUT, .total = 1, .token = open.token };
		if (i != 1)
			assert(video_call(&m, &device, &process, &target, (void *)&planes, sizeof(planes)) == VIDEO_OK);
		h.result = i == 2 ? VIDEO_NO_COPY : VIDEO_COPIED;
		h.stale = i == 3;
		assert(video_call(&m, &device, &process, &q, bytes, 1) == (i == 3 ? VIDEO_REJECTED : VIDEO_OK));
		if (i == 0) assert(!q.total && q.width == 32 && q.height == 16);
		if (i == 1 || i == 2) {
			assert(q.total == 768);
			q.op = VIDEO_GET;
			assert(video_call(&m, &device, &process, &q, bytes, 768) == VIDEO_OK);
		}
	}
	assert(!h.count && h.copied == 1 && h.reads == 2 && h.freed == 3);
	h.stale = 0;
	for (int full = 1; full >= 0; --full) {
		h.full = full;
		assert(video_call(&m, &device, &process, &open, NULL, 0) == VIDEO_OK);
		target.token = open.token;
		assert(video_call(&m, &device, &process, &target, (void *)&planes, sizeof(planes)) == VIDEO_OK);
		struct video_request q = { .op = VIDEO_PUT, .total = 1, .token = open.token };
		h.result = VIDEO_FAILED;
		assert(video_call(&m, &device, &process, &q, bytes, 1) == (full ? VIDEO_REJECTED : VIDEO_LOST));
		assert(h.freed == 3); // Never FREE a copy with unknown completion.
	}
	video_reset(&m);

	// 10-bit IOSurface copy and P010 READ_SURFACE fallback.
	h.count = h.copied = h.reads = h.freed = h.full = h.stale = 0;
	h.protected = h.grant = 1;
	assert(video_probe(&m) == VIDEO_OK);
	struct video_request open10 = { .op = VIDEO_OPEN, .codec = VDEC_CODEC_VP9 | VIDEO_CODEC_10BIT,
					.width = 32, .height = 16, .offset = VIDEO_GPU };
	assert(video_call(&m, &device, &process, &open10, NULL, 0) == VIDEO_OK);
	assert(open10.total == VIDEO_GPU);
	target.token = open10.token;
	planes.pitch[0] = planes.pitch[1] = 64;
	for (int i = 0; i < 2; ++i) {
		struct video_request q = { .op = VIDEO_PUT, .total = 1, .token = open10.token };
		assert(video_call(&m, &device, &process, &target, (void *)&planes, sizeof(planes)) == VIDEO_OK);
		h.result = i ? VIDEO_NO_COPY : VIDEO_COPIED;
		assert(video_call(&m, &device, &process, &q, bytes, 1) == VIDEO_OK);
		if (!i) {
			assert(!q.total && q.width == 32 && q.height == 16);
		} else {
			assert(q.total == 1536);
			q.op = VIDEO_GET;
			assert(video_call(&m, &device, &process, &q, bytes, 1536) == VIDEO_OK);
		}
	}
	assert(h.copied == 1 && h.reads == 1 && h.freed == 2);
	assert(video_exit(&m, &device) == VIDEO_OK && !h.count);

	// 8K P010 exceeds VIDEO_PROCESS_BYTES: works via GPU copy, refuses byte fallback cleanly.
	struct video_request open8k = { .op = VIDEO_OPEN, .codec = VDEC_CODEC_AV1 | VIDEO_CODEC_10BIT,
					.width = 7680, .height = 4320, .offset = VIDEO_GPU };
	h.grant = 0; // helper refuses IOSurface -> close host session and fail OPEN
	assert(video_call(&m, &device, &process, &open8k, NULL, 0) == VIDEO_INVALID && !h.count);
	h.grant = 1;
	assert(video_call(&m, &device, &process, &open8k, NULL, 0) == VIDEO_OK && open8k.total == VIDEO_GPU);
	target.token = open8k.token;
	struct video_request q8k = { .op = VIDEO_PUT, .total = 1, .token = open8k.token };
	assert(video_call(&m, &device, &process, &target, (void *)&planes, sizeof(planes)) == VIDEO_OK);
	h.result = VIDEO_COPIED;
	assert(video_call(&m, &device, &process, &q8k, bytes, 1) == VIDEO_OK && !q8k.total);
	assert(video_call(&m, &device, &process, &target, (void *)&planes, sizeof(planes)) == VIDEO_OK);
	q8k.total = 1;
	h.result = VIDEO_NO_COPY; // cannot READ_SURFACE 99.5 MB into 64 MiB budget
	assert(video_call(&m, &device, &process, &q8k, bytes, 1) == VIDEO_REJECTED);
	assert(!h.count && h.copied == 2 && h.reads == 1 && h.freed == 4);
	video_reset(&m);
}

static void test_10bit_limits_and_probe(void)
{
	struct host h = {0};
	struct video_mux m = { .io = &h, .transfer = simulate, .receive = receive, .alloc = allocate, .release = free };
	int dev[4], proc = 0;

	assert(video_bytes(3840, 2160, 0) == 12441600u);
	assert(video_bytes(3840, 2160, 1) == 24883200u);
	assert(video_bytes(7680, 4320, 0) == 49766400u);
	assert(video_bytes(7680, 4320, 1) == 99532800u);
	assert(video_bytes(31, 15, 0) == 721u && video_bytes(31, 15, 1) == 1442u);
	assert(!video_bytes(0, 16, 1) && !video_bytes(8193, 16, 1) && !video_bytes(UINT32_MAX, 1, 1));

	// Per-codec 10-bit refusal: Mac refuses AV1 10-bit, grants VP9 + HEVC 10-bit.
	h.reject_10bit = VIDEO_BIT(VDEC_CODEC_AV1);
	assert(video_probe(&m) == VIDEO_OK && !h.count);
	assert(m.profiles == (VIDEO_BIT(VDEC_CODEC_H264) | VIDEO_BIT(VDEC_CODEC_VP9) |
			      VIDEO_BIT(VDEC_CODEC_AV1) | VIDEO_BIT(VDEC_CODEC_HEVC) |
			      VIDEO_BIT_10(VDEC_CODEC_VP9) | VIDEO_BIT_10(VDEC_CODEC_HEVC)));

	// Older helper ignores VDEC_OPEN_10BIT and returns OK without VDEC_FEAT_10BIT:
	// driver must close each session and offer no 10-bit profile.
	h.reject_10bit = 0;
	h.ignore_10bit = VIDEO_MASK_8BIT;
	assert(video_probe(&m) == VIDEO_OK && !h.count);
	assert((m.profiles & VIDEO_MASK_10BIT) == 0);
	assert(m.profiles == (VIDEO_BIT(VDEC_CODEC_H264) | VIDEO_BIT(VDEC_CODEC_VP9) |
			      VIDEO_BIT(VDEC_CODEC_AV1) | VIDEO_BIT(VDEC_CODEC_HEVC)));

	// Helper granting VDEC_FEAT_10BIT unasked is a protocol error.
	h.ignore_10bit = 0;
	h.bogus_10bit = 1;
	assert(video_probe(&m) == VIDEO_LOST);
	h.bogus_10bit = 0;
	h.count = 0;
	assert(video_probe(&m) == VIDEO_OK && !h.count);
	assert((m.profiles & VIDEO_MASK_10BIT) ==
	       (VIDEO_BIT_10(VDEC_CODEC_VP9) | VIDEO_BIT_10(VDEC_CODEC_AV1) | VIDEO_BIT_10(VDEC_CODEC_HEVC)));

	// Invalid OPEN combinations.
	struct video_request bad = { .op = VIDEO_OPEN, .codec = VDEC_CODEC_H264 | VIDEO_CODEC_10BIT,
				     .width = 1280, .height = 720 };
	assert(video_call(&m, &dev[0], &proc, &bad, NULL, 0) == VIDEO_INVALID);
	bad.codec = VDEC_CODEC_VP9 | 0x200u;
	assert(video_call(&m, &dev[0], &proc, &bad, NULL, 0) == VIDEO_INVALID);
	bad.codec = VDEC_CODEC_VP9 | VIDEO_CODEC_10BIT;
	bad.width = 7680;
	bad.height = 4320; // 99.5 MB > 64 MiB in byte mode
	assert(video_call(&m, &dev[0], &proc, &bad, NULL, 0) == VIDEO_INVALID && !h.count);

	// 4K P010 (24.9 MB) fits twice in 64 MiB; third concurrent unread picture in same process is BUSY.
	struct video_request open4k = { .op = VIDEO_OPEN, .codec = VDEC_CODEC_HEVC | VIDEO_CODEC_10BIT,
					.width = 3840, .height = 2160 };
	uint32_t tok[3];
	uint8_t au = 1;
	for (int i = 0; i < 3; ++i) {
		assert(video_call(&m, &dev[i], &proc, &open4k, NULL, 0) == VIDEO_OK);
		tok[i] = open4k.token;
		struct video_request put = { .op = VIDEO_PUT, .total = 1, .token = tok[i] };
		enum video_result rc = video_call(&m, &dev[i], &proc, &put, &au, 1);
		if (i < 2) assert(rc == VIDEO_OK && put.total == 24883200u);
		else assert(rc == VIDEO_BUSY);
	}
	for (int i = 0; i < 3; ++i) assert(video_exit(&m, &dev[i]) == VIDEO_OK);
	assert(!h.count && !video_active(&m));
	video_reset(&m);
}

int main(void)
{
	test_surface_metadata();
	test_import();
	test_10bit_limits_and_probe();
	struct host h = { .old = 1 };
	struct video_mux m = { .io = &h, .transfer = simulate, .receive = receive, .alloc = allocate, .release = free };
	struct video_request open = { .op = VIDEO_OPEN, .codec = VDEC_CODEC_VP9, .width = 32, .height = 16 };
	int devices[17], procs[5];
	uint32_t tokens[16];
	uint8_t bytes[768] = {0};

	m.stamp = INT64_MAX - 1;
	assert(video_stamp(&m) == INT64_MAX && video_stamp(&m) == 1);
	m.stamp = UINT64_MAX;
	assert(video_stamp(&m) == 1);
	assert(video_probe(&m) == VIDEO_LOST && !m.profiles && !h.count);
	h.old = 0;
	h.prefix = 2;
	h.av1_missing = 1;
	assert(video_probe(&m) == VIDEO_OK && !h.count);
	assert(m.profiles == (VIDEO_BIT(VDEC_CODEC_VP9) | VIDEO_BIT(VDEC_CODEC_H264) | VIDEO_BIT(VDEC_CODEC_HEVC) |
			      VIDEO_BIT_10(VDEC_CODEC_VP9) | VIDEO_BIT_10(VDEC_CODEC_HEVC)));
	uint32_t initial = h.serial;
	for (int i = 0; i < 17; ++i) {
		struct video_request probe = { .op = VIDEO_PROBE };
		assert(video_call(&m, devices + i, procs, &probe, NULL, 0) == VIDEO_OK);
		assert(probe.codec == m.profiles && h.serial == initial);
	}
	// Reacquiring the exclusive handle still resets the previous owner.
	h.av1_missing = 0;
	assert(video_probe(&m) == VIDEO_OK && !h.count && h.serial == initial + 7);
	assert(m.profiles & VIDEO_BIT(VDEC_CODEC_AV1));
	assert(m.profiles & VIDEO_BIT_10(VDEC_CODEC_AV1));
	video_reset(&m);
	assert(!m.profiles);
	assert(video_probe(&m) == VIDEO_OK && !h.count && (m.profiles & VIDEO_BIT(VDEC_CODEC_AV1)));
	assert(video_size(8192, 4352) && !video_size(8192, 4353) && !video_size(UINT32_MAX, 1));
	for (int i = 0; i < 16; ++i) {
		assert(video_call(&m, devices + i, procs + i/4, &open, NULL, 0) == VIDEO_OK);
		tokens[i] = open.token;
		if (!i) {
			h.av1_missing = 1;
			assert(video_probe(&m) == VIDEO_OK && h.count == 1 && !(m.profiles & VIDEO_BIT(VDEC_CODEC_AV1)));
			h.av1_missing = 0;
			assert(video_probe(&m) == VIDEO_OK && h.count == 1 && (m.profiles & VIDEO_BIT(VDEC_CODEC_AV1)));
			m.serial = UINT32_MAX;
		}
		else assert(tokens[i] != tokens[0]);
		if (i == 3) assert(video_call(&m, devices + 4, procs, &open, NULL, 0) == VIDEO_BUSY);
	}
	assert(video_probe(&m) == VIDEO_BUSY);
	assert(h.count == 16 && video_call(&m, devices + 16, procs + 4, &open, NULL, 0) == VIDEO_BUSY);
	struct video_request q = { .op = VIDEO_PUT, .total = 15, .token = tokens[0] };
	assert(video_call(&m, devices + 1, procs, &q, bytes, 8) == VIDEO_INVALID);
	assert(video_call(&m, devices, procs + 1, &q, bytes, 8) == VIDEO_INVALID);
	assert(video_call(&m, devices, procs, &q, bytes, 8) == VIDEO_OK);
	q.offset = UINT32_MAX;
	assert(video_call(&m, devices, procs, &q, bytes, 7) == VIDEO_INVALID);
	q.offset = 8;
	assert(video_call(&m, devices, procs, &q, bytes, 8) == VIDEO_INVALID);
	assert(video_call(&m, devices, procs, &q, bytes, 7) == VIDEO_OK);
	q.op = VIDEO_GET;
	q.offset = 0;
	assert(q.total == sizeof(bytes));
	assert(video_call(&m, devices, procs, &q, bytes, 7) == VIDEO_OK);
	assert(video_call(&m, devices, procs, &q, bytes, 7) == VIDEO_INVALID);
	q.offset = 7;
	assert(video_call(&m, devices, procs, &q, bytes + 7, sizeof(bytes)-7) == VIDEO_OK);
	assert(bytes[0] && bytes[0] == bytes[767]);
	for (int i = 1; i <= 3; i++) {
		h.wrong = i == 1;
		h.reject = i == 2;
		h.large = i == 3;
		q = (struct video_request){ .op = VIDEO_PUT, .total = 1, .token = tokens[i] };
		assert(video_call(&m, devices + i, procs, &q, bytes, 1) == VIDEO_REJECTED);
		assert(h.count == 16u - i);
	}
	q.total = 128;
	q.token = tokens[0];
	assert(video_call(&m, devices, procs, &q, bytes, 1) == VIDEO_OK);
	assert(video_exit(&m, devices) == VIDEO_OK && h.count == 12);
	assert(video_call(&m, devices, procs, &q, bytes, 1) == VIDEO_INVALID);
	for (int i = 4; i < 16; ++i) assert(video_exit(&m, devices+i) == VIDEO_OK);
	assert(!h.count && !video_active(&m));
	for (int closing = 0; closing < 2; closing++) {
		h.serial = 0;
		for (int i = 0; i < 2; i++) {
			assert(video_call(&m, devices + i, procs, &open, NULL, 0) == VIDEO_OK);
			tokens[i] = open.token;
		}
		// One partial unit is still charged to the other session.
		q = (struct video_request){ .op = VIDEO_PUT, .total = 2, .token = tokens[1] };
		assert(video_call(&m, devices + 1, procs, &q, bytes, 1) == VIDEO_OK);
		h.count = h.serial = 0;
		q = (struct video_request){ .op = closing ? VIDEO_CLOSE : VIDEO_PUT, .total = 1, .token = tokens[0] };
		assert(video_call(&m, devices, procs, &q, bytes, !closing) == VIDEO_LOST);
		video_reset(&m); // disconnect on VIDEO_LOST
		assert(!video_active(&m) && video_probe(&m) == VIDEO_OK);
		h.serial = 0;
		assert(video_call(&m, devices, procs, &open, NULL, 0) == VIDEO_OK);
		assert(open.token != tokens[0] && open.token != tokens[1]);
		q = (struct video_request){ .op = VIDEO_GET, .token = tokens[1] };
		assert(video_call(&m, devices + 1, procs, &q, bytes, 1) == VIDEO_INVALID);
		assert(video_exit(&m, devices) == VIDEO_OK && !h.count);
	}
	// The new helper allocates id 1 while the old session is idle.
	assert(video_call(&m, devices, procs, &open, NULL, 0) == VIDEO_OK && h.serial > 1);
	h.count = h.serial = 0;
	assert(video_call(&m, devices + 1, procs, &open, NULL, 0) == VIDEO_LOST);
	video_reset(&m);
	h.count = 0;
	assert(video_probe(&m) == VIDEO_OK && !video_active(&m));
	video_reset(&m);
	puts("Video sessions, ownership, limits, short transfers and cleanup passed");
}
