// SPDX-License-Identifier: MIT
// A socket in place of KosmVdec. Exercise the same session table, frame
// assembly, wire requests, reply checks and download chunks as Windows.
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include "dxva-types.h"
#include "../../guest/drivers/windows-pvg/ruxnwddm/vdec_mux.h"
#include "../../guest/drivers/windows-pvg/ruxnwddm/dxva_vp9.h"
#include "../../guest/drivers/windows-pvg/ruxnwddm/dxva_av1.h"
#include "../../guest/drivers/windows-pvg/ruxnwddm/dxva_hevc.h"

_Static_assert(sizeof(DXVA_PicParams_AV1) == 912 && offsetof(DXVA_PicParams_AV1, format) == 284, "AV1 record layout");
_Static_assert(offsetof(DXVA_PicParams_AV1, CurrPicTextureIndex) == 16, "AV1 texture index");
_Static_assert(sizeof(DXVA_Slice_H264_Short) == 10 && sizeof(DXVA_Slice_HEVC_Short) == 10, "slice layout");
static struct dxva_av1 a;

static int transfer(void *ctx, int writing, void *data, uint32_t len)
{
	int fd = *(int *)ctx;
	while (len) {
		uint8_t discard[4096];
		uint32_t n = len > sizeof(discard) ? sizeof(discard) : len;
		ssize_t done = writing ? write(fd, data, n) : read(fd, data ? data : discard, n);
		if (done <= 0) return 0;
		len -= done;
		if (data) data = (uint8_t *)data + done;
	}
	return 1;
}

static uint32_t receive(void *ctx, const uint8_t **data)
{
	static uint8_t reply[4096];
	*data = reply;
	ssize_t n = read(*(int *)ctx, reply, sizeof(reply));
	return n > 0 ? (uint32_t)n : 0;
}

static void *allocate(uint32_t n) { return malloc(n); }
static int fd, ten;
static struct video_mux m = { .io = &fd, .transfer = transfer, .receive = receive, .alloc = allocate, .release = free };
static uint32_t w, h, token;

uint32_t probe(int socket)
{
	fd = socket;
	m.stamp = 0x7123456789abcdefull;
	if (video_probe(&m)) return 0;
	struct video_request q = { .op = VIDEO_PROBE };
	if (video_call(&m, &fd, &m, &q, NULL, 0)) return 0;
	return q.codec;
}

int begin_fmt(int socket, uint32_t codec, uint32_t width, uint32_t height, int ten_bit)
{
	fd = socket;
	w = width;
	h = height;
	ten = ten_bit ? 1 : 0;
	m.stamp = 0x7123456789abcdefull;
	struct video_request q = {
		.op = VIDEO_OPEN,
		.codec = codec | (ten ? VIDEO_CODEC_10BIT : 0u),
		.width = w,
		.height = h,
	};
	if (video_probe(&m) || video_call(&m, &fd, &m, &q, NULL, 0)) return 0;
	token = q.token;
	return video_active(&m);
}

int begin(int socket, uint32_t codec, uint32_t width, uint32_t height)
{
	return begin_fmt(socket, codec, width, height, 0);
}

int finish(void)
{
	int ok = video_exit(&m, &fd) == VIDEO_OK && !video_active(&m);
	av1_forget(&a.state);
	video_reset(&m);
	ten = 0;
	return ok;
}

static int picture(const uint8_t *unit, uint32_t len, uint8_t *out)
{
	struct video_request q = { .op = VIDEO_PUT, .total = len, .token = token };
	for (uint32_t at = 0; at < len;) {
		uint32_t n = len - at < VIDEO_CHUNK ? len - at : VIDEO_CHUNK;
		q.offset = at;
		if (video_call(&m, &fd, &m, &q, (uint8_t *)unit + at, n)) return 0;
		at += n;
	}
	if (q.width != w || q.height != h || q.total != video_bytes(w, h, ten)) return 0;
	q.op = VIDEO_GET;
	for (uint32_t at = 0; at < q.total;) {
		uint32_t n = q.total - at < VIDEO_CHUNK ? q.total - at : VIDEO_CHUNK;
		q.offset = at;
		if (video_call(&m, &fd, &m, &q, out + at, n)) return 0;
		at += n;
	}
	return 1;
}

int vp9(const uint8_t *bits, uint32_t size, uint8_t *out)
{
	DXVA_PicParams_VP9 p = {
		.width = w, .height = h,
		.profile = ten ? 2 : 0,
		.BitDepthMinus8Luma = ten ? 2 : 0,
		.BitDepthMinus8Chroma = ten ? 2 : 0,
	};
	DXVA_Slice_VPx_Short s = { .SliceBytesInBuffer = size };
	const uint8_t *au;
	uint32_t len;
	return dxva_vp9(&p, &s, bits, size, w, h, ten, &au, &len) && picture(au, len, out);
}

int av1(const DXVA_PicParams_AV1 *p, const DXVA_Tile_AV1 *tiles, uint32_t count,
	const uint8_t *bits, uint32_t size, uint8_t *out)
{
	struct bs_writer au = {0};
	int ok = dxva_av1_build(&a, &au, p, tiles, count, bits, size, w, h, ten != 0) && picture(au.buf, au.len, out);
	bs_free(&au);
	return ok;
}

// Hash only the active NV12 bytes, in the same order as d3d11vdec.
uint64_t reference_hash(const uint8_t *bytes, uint32_t len)
{
	uint64_t hash = 14695981039346656037ull;
	for (uint32_t i = 0; i < len; ++i) hash = (hash ^ bytes[i]) * 1099511628211ull;
	return hash;
}

// SPS and PPS of the progressive High test stream made in dxva-nal.py.
int h264(const DXVA_Slice_H264_Short *s, uint32_t count, const uint8_t *bits, uint32_t size, uint8_t *nv12, DXVA_PicParams_H264 *params)
{
	DXVA_PicParams_H264 d = {0};
	DXVA_Qmatrix_H264 q;
	memset(&q, 16, sizeof(q));
	d.wFrameWidthInMbsMinus1 = w / 16 - 1;
	d.wFrameHeightInMbsMinus1 = h / 16 - 1;
	d.chroma_format_idc = d.frame_mbs_only_flag = d.direct_8x8_inference_flag = 1;
	d.num_ref_frames = 4;
	d.log2_max_pic_order_cnt_lsb_minus4 = 2;
	d.entropy_coding_mode_flag = d.weighted_pred_flag = d.transform_8x8_mode_flag = 1;
	d.num_ref_idx_l0_active_minus1 = 3;
	d.weighted_bipred_idc = 2;
	d.pic_init_qp_minus26 = -3;
	d.chroma_qp_index_offset = d.second_chroma_qp_index_offset = -2;
	d.deblocking_filter_control_present_flag = 1;
	struct bs_writer au = {0};
	int ok = dxva_h264_build(&au, &d, &q, s, count, bits, size, w, h) && picture(au.buf, au.len, nv12);
	bs_free(&au);
	*params = d;
	return ok ? (int)sizeof(d) : 0;
}

int hevc(const DXVA_Slice_HEVC_Short *s, uint32_t count, const uint8_t *bits, uint32_t size,
	 uint8_t *out, DXVA_PicParams_HEVC *params, const int32_t *refs)
{
	DXVA_PicParams_HEVC d = {0};
	d.PicWidthInMinCbsY = w / 8;
	d.PicHeightInMinCbsY = h / 8;
	d.chroma_format_idc = 1;
	d.bit_depth_luma_minus8 = ten ? 2 : 0;
	d.bit_depth_chroma_minus8 = ten ? 2 : 0;
	d.log2_max_pic_order_cnt_lsb_minus4 = d.sps_max_dec_pic_buffering_minus1 = 4;
	d.log2_diff_max_min_luma_coding_block_size = d.log2_diff_max_min_transform_block_size = 3;
	d.sample_adaptive_offset_enabled_flag = d.sps_temporal_mvp_enabled_flag = 1;
	d.strong_intra_smoothing_enabled_flag = d.sign_data_hiding_enabled_flag = 1;
	d.cu_qp_delta_enabled_flag = d.diff_cu_qp_delta_depth = 1;
	d.weighted_pred_flag = d.pps_loop_filter_across_slices_enabled_flag = 1;
	if (refs) {
		d.num_short_term_ref_pic_sets = 1;
		memset(d.RefPicList, 0xff, sizeof(d.RefPicList));
		memset(d.RefPicSetStCurrBefore, 0xff, sizeof(d.RefPicSetStCurrBefore));
		memset(d.RefPicSetStCurrAfter, 0xff, sizeof(d.RefPicSetStCurrAfter));
		memset(d.RefPicSetLtCurr, 0xff, sizeof(d.RefPicSetLtCurr));
		unsigned neg = 0, pos = 0;
		for (int i = 0; i < 15 && refs[i]; ++i) {
			d.RefPicList[i].bPicEntry = (uint8_t)i;
			d.PicOrderCntValList[i] = refs[i];
			if (!refs[i + 15]) continue;
			if (refs[i] < 0 && neg < 8) d.RefPicSetStCurrBefore[neg++] = (uint8_t)i;
			else if (refs[i] > 0 && pos < 8) d.RefPicSetStCurrAfter[pos++] = (uint8_t)i;
			else return 0;
		}
	}
	struct bs_writer au = {0};
	int ok = dxva_hevc_build(&au, &d, NULL, s, count, bits, size, w, h, ten != 0) && picture(au.buf, au.len, out);
	bs_free(&au);
	*params = d;
	return ok ? (int)sizeof(d) : 0;
}

// Exercise multiple owners against the real helper as well as the
// simulated replies in vdec-mux.c. One channel, no concurrent readers.
int owners(int socket, uint32_t width, uint32_t height, const uint8_t *key, uint32_t bytes, uint8_t *nv12)
{
	int devices[17], processes[5];
	uint32_t tokens[16];
	struct video_request q = { .op = VIDEO_OPEN, .codec = VDEC_CODEC_VP9, .width = width, .height = height };
	fd = socket;
	if (video_probe(&m) || bytes <= 1 || bytes > VIDEO_CHUNK) return 0;
	for (unsigned i = 0; i < 16; ++i) {
		if (video_call(&m, devices + i, processes + i / 4, &q, NULL, 0) != VIDEO_OK) return 0;
		tokens[i] = q.token;
	}
	if (video_call(&m, devices + 16, processes + 4, &q, NULL, 0) != VIDEO_BUSY) return 0;
	uint8_t bad = 0;
	q = (struct video_request){ .op = VIDEO_PUT, .total = 1, .token = tokens[0] };
	if (video_call(&m, devices, processes, &q, &bad, 1) != VIDEO_REJECTED) return 0;
	q = (struct video_request){ .op = VIDEO_PUT, .total = bytes, .token = tokens[1] };
	if (video_call(&m, devices + 1, processes, &q, (uint8_t *)key, 1) || video_exit(&m, devices + 1)) return 0;
	for (int i = 2; i < 16; ++i) {
		q = (struct video_request){ .op = VIDEO_PUT, .total = bytes, .token = tokens[i] };
		if (video_call(&m, devices + i, processes + i/4, &q, (uint8_t *)key, bytes)) return 0;
		if (q.total != video_bytes(width, height, 0)) return 0;
		if (i == 15) {
			q.op = VIDEO_GET;
			for (uint32_t at = 0; at < q.total;) {
				uint32_t n = q.total - at < VIDEO_CHUNK ? q.total - at : VIDEO_CHUNK;
				q.offset = at;
				if (video_call(&m, devices + i, processes + i/4, &q, nv12 + at, n)) return 0;
				at += n;
			}
		}
		if (video_exit(&m, devices + i)) return 0;
	}
	return !video_active(&m);
}
