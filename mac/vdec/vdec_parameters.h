// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
#ifndef GUESTHOUSE_VDEC_PARAMETERS_H
#define GUESTHOUSE_VDEC_PARAMETERS_H

#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "vdec_proto.h"

#define MAX_PS_COUNT VDEC_PS_COUNT
#define MAX_PS_BYTES VDEC_PS_BYTES
/* Frames a session holds back for display order: the most any H.264 or HEVC stream may need
 * (a DPB of 16). Held frames are packed NV12, 3.1 MB at 1920x1080, 12.4 MB at 3840x2160. */
#define MAX_HELD 16

struct vdec_ps {
	uint8_t data[MAX_PS_BYTES];
	size_t len;
	int id; /* its parameter-set id, -1 if it could not be read */
};

struct h264_order {
	uint32_t frame_bits, poc_bits, next_poc;
	bool consecutive;
};

/* A set with the id of a stored one replaces it (a stream that changes resolution sends new
 * sets under the old ids; the format description must not hold both). The newest set is last. */
static bool ps_store(struct vdec_ps *arr, size_t *count, const uint8_t *nal, size_t len, int id) {
	if (len > MAX_PS_BYTES) return false;
	for (size_t i = 0; i < *count; i++) {
		if (arr[i].len == len && memcmp(arr[i].data, nal, len) == 0)
			return false;
	}
	for (size_t i = 0; id >= 0 && i < *count; i++) {
		if (arr[i].id == id) {
			memmove(&arr[i], &arr[i + 1], sizeof(arr[0]) * (*count - i - 1));
			(*count)--;
			break;
		}
	}
	if (*count >= MAX_PS_COUNT) {
		memmove(&arr[0], &arr[1], sizeof(arr[0]) * (MAX_PS_COUNT - 1));
		*count = MAX_PS_COUNT - 1;
	}
	memcpy(arr[*count].data, nal, len);
	arr[*count].len = len;
	arr[*count].id = id;
	(*count)++;
	return true;
}

/* How deep a stream reorders, read from its sequence parameter set: the number of frames that may
 * come before a frame in decode order and after it in presentation order. */

struct rbsp {
	uint8_t b[MAX_PS_BYTES];
	size_t len;  /* bytes */
	size_t pos;  /* bits */
	bool bad;    /* read past the end */
};

/* The NAL without its emulation-prevention bytes (00 00 03 -> 00 00). */
static void rbsp_init(struct rbsp *r, const uint8_t *nal, size_t len) {
	size_t zeros = 0;
	r->len = 0;
	r->pos = 0;
	r->bad = false;
	for (size_t i = 0; i < len && r->len < sizeof(r->b); i++) {
		if (zeros >= 2 && nal[i] == 3) {
			zeros = 0;
			continue;
		}
		zeros = nal[i] == 0 ? zeros + 1 : 0;
		r->b[r->len++] = nal[i];
	}
}

static uint32_t rb_u(struct rbsp *r, unsigned n) {
	uint32_t v = 0;
	for (unsigned i = 0; i < n; i++) {
		if (r->pos >= r->len * 8) {
			r->bad = true;
			return 0;
		}
		v = (v << 1) | ((r->b[r->pos >> 3] >> (7 - (r->pos & 7))) & 1u);
		r->pos++;
	}
	return v;
}

static uint32_t rb_ue(struct rbsp *r) {
	unsigned zeros = 0;
	while (rb_u(r, 1) == 0) {
		if (r->bad || ++zeros > 31) {
			r->bad = true;
			return 0;
		}
	}
	return (uint32_t)(((uint64_t)1 << zeros) - 1 + rb_u(r, zeros));
}

static void h264_hrd_skip(struct rbsp *r) {
	uint32_t cpb_minus1 = rb_ue(r);
	if (r->bad || cpb_minus1 >= 32) {
		r->bad = true;
		return;
	}
	uint32_t cpb_cnt = cpb_minus1 + 1;
	rb_u(r, 8);
	for (uint32_t i = 0; i < cpb_cnt && !r->bad; i++) {
		rb_ue(r);
		rb_ue(r);
		rb_u(r, 1);
	}
	rb_u(r, 20);
}

/* H.264 (the NAL with its header): max_num_reorder_frames from the VUI when it is there; else 0 for
 * Baseline and the intra profiles, which have no B slices, and else what the standard infers, the
 * DPB size of the level (4 frames at 1920x1080 level 4.x, 5 at 3840x2160 level 5.1). -1: unreadable. */
static int sps_reorder_h264(const uint8_t *nal, size_t len, struct h264_order *order) {
	*order = (struct h264_order){0};
	struct rbsp *r = malloc(sizeof(*r));
	if (!r) return -1;
	rbsp_init(r, nal, len);
	rb_u(r, 8);
	bool separate_planes = false;
	uint32_t profile = rb_u(r, 8), constraints = rb_u(r, 8), level = rb_u(r, 8);
	rb_ue(r);
	if (profile == 100 || profile == 110 || profile == 122 || profile == 244 || profile == 44 ||
	    profile == 83 || profile == 86 || profile == 118 || profile == 128 || profile == 138 ||
	    profile == 139 || profile == 134 || profile == 135) {
		uint32_t chroma_format = rb_ue(r);
		if (chroma_format == 3) separate_planes = rb_u(r, 1);
		rb_ue(r);
		rb_ue(r);
		rb_u(r, 1);
		if (rb_u(r, 1)) {
			for (int i = 0; i < (chroma_format != 3 ? 8 : 12) && !r->bad; i++) {
				if (!rb_u(r, 1)) continue;
				int size = i < 6 ? 16 : 64, last = 8, next = 8;
				for (int j = 0; j < size && !r->bad; j++) {
					if (next != 0) {
						uint32_t ue = rb_ue(r);
						/* delta_scale is -128..127; anything else is not a
						 * stream, and must not reach the sum below */
						if (ue > 255) {
							r->bad = true;
							break;
						}
						int delta = (ue & 1) ? (int)((ue + 1) / 2) : -(int)(ue / 2);
						next = (last + delta + 256) % 256;
					}
					last = next == 0 ? last : next;
				}
			}
		}
	}
	uint32_t frame_minus4 = rb_ue(r), poc_minus4 = 0;
	uint32_t poc_type = rb_ue(r);
	if (poc_type == 0) {
		poc_minus4 = rb_ue(r);
	} else if (poc_type == 1) {
		rb_u(r, 1);
		rb_ue(r);
		rb_ue(r);
		uint32_t n = rb_ue(r);
		if (n > 255) r->bad = true;
		for (uint32_t i = 0; i < n && !r->bad; i++) rb_ue(r);
	}
	rb_ue(r);
	rb_u(r, 1);
	uint32_t mbs_w = rb_ue(r) + 1, map_h = rb_ue(r) + 1;
	uint32_t frame_mbs_only = rb_u(r, 1);
	if (!frame_mbs_only) rb_u(r, 1);
	rb_u(r, 1);
	if (rb_u(r, 1)) {
		rb_ue(r);
		rb_ue(r);
		rb_ue(r);
		rb_ue(r);
	}
	int reorder = -1;
	if (rb_u(r, 1)) { /* VUI */
		if (rb_u(r, 1) && rb_u(r, 8) == 255) rb_u(r, 32);
		if (rb_u(r, 1)) rb_u(r, 1);
		if (rb_u(r, 1)) {
			rb_u(r, 4);
			if (rb_u(r, 1)) rb_u(r, 24);
		}
		if (rb_u(r, 1)) {
			rb_ue(r);
			rb_ue(r);
		}
		if (rb_u(r, 1)) {
			rb_u(r, 32);
			rb_u(r, 32);
			rb_u(r, 1);
		}
		uint32_t nal_hrd = rb_u(r, 1);
		if (nal_hrd) h264_hrd_skip(r);
		uint32_t vcl_hrd = rb_u(r, 1);
		if (vcl_hrd) h264_hrd_skip(r);
		if (nal_hrd || vcl_hrd) rb_u(r, 1);
		rb_u(r, 1);
		if (rb_u(r, 1)) { /* bitstream_restriction */
			rb_u(r, 1);
			rb_ue(r);
			rb_ue(r);
			rb_ue(r);
			rb_ue(r);
			uint32_t n = rb_ue(r);
			rb_ue(r);
			if (!r->bad) reorder = n > MAX_HELD - 1 ? MAX_HELD - 1 : (int)n;
		}
	}
	bool bad = r->bad;
	free(r);
	if (reorder >= 0) return reorder;
	if (profile == 66 || ((constraints & 0x10u) && (profile == 44 || profile == 86 || profile == 100 ||
							 profile == 110 || profile == 122 || profile == 244)))
		return 0;
	if (bad) return -1;
	if (poc_type == 2) return 0; /* decoding order is output order */
	if (poc_type == 0 && frame_mbs_only && !separate_planes && frame_minus4 <= 12 && poc_minus4 <= 12) {
		order->frame_bits = frame_minus4 + 4;
		order->poc_bits = poc_minus4 + 4;
	}
	static const struct { uint32_t level, mbs; } dpb[] = {
		{ 9, 396 }, { 10, 396 }, { 11, 900 }, { 12, 2376 }, { 13, 2376 }, { 20, 2376 }, { 21, 4752 },
		{ 22, 8100 }, { 30, 8100 }, { 31, 18000 }, { 32, 20480 }, { 40, 32768 }, { 41, 32768 },
		{ 42, 34816 }, { 50, 110400 }, { 51, 184320 }, { 52, 184320 }, { 60, 696320 }, { 61, 696320 },
		{ 62, 696320 },
	};
	uint64_t frame_mbs = (uint64_t)mbs_w * map_h * (frame_mbs_only ? 1 : 2);
	for (size_t i = 0; i < sizeof(dpb) / sizeof(dpb[0]); i++) {
		if (dpb[i].level == level && frame_mbs) {
			uint64_t n = dpb[i].mbs / frame_mbs;
			return n > MAX_HELD - 1 ? MAX_HELD - 1 : (int)n;
		}
	}
	return -1;
}

/* profile_tier_level of an HEVC SPS */
static void hevc_skip_ptl(struct rbsp *r, uint32_t max_sub) {
	rb_u(r, 32); /* general profile, tier and level: 96 bits */
	rb_u(r, 32);
	rb_u(r, 32);
	uint32_t prof_present = 0, level_present = 0;
	for (uint32_t i = 0; i < max_sub; i++) {
		prof_present |= rb_u(r, 1) << i;
		level_present |= rb_u(r, 1) << i;
	}
	if (max_sub > 0)
		for (uint32_t i = max_sub; i < 8; i++) rb_u(r, 2);
	for (uint32_t i = 0; i < max_sub; i++) {
		if (prof_present & (1u << i)) {
			rb_u(r, 32);
			rb_u(r, 32);
			rb_u(r, 24);
		}
		if (level_present & (1u << i)) rb_u(r, 8);
	}
}

/* HEVC (the NAL with its header): sps_max_num_reorder_pics of the highest sub-layer. -1: unreadable. */
static int sps_reorder_hevc(const uint8_t *nal, size_t len) {
	struct rbsp *r = malloc(sizeof(*r));
	if (!r) return -1;
	rbsp_init(r, nal, len);
	rb_u(r, 16);
	rb_u(r, 4);
	uint32_t max_sub = rb_u(r, 3);
	rb_u(r, 1);
	hevc_skip_ptl(r, max_sub);
	rb_ue(r);
	if (rb_ue(r) == 3) rb_u(r, 1);
	rb_ue(r);
	rb_ue(r);
	if (rb_u(r, 1)) {
		rb_ue(r);
		rb_ue(r);
		rb_ue(r);
		rb_ue(r);
	}
	rb_ue(r);
	rb_ue(r);
	rb_ue(r);
	uint32_t all_layers = rb_u(r, 1);
	uint32_t reorder = 0;
	for (uint32_t i = all_layers ? 0 : max_sub; i <= max_sub && !r->bad; i++) {
		rb_ue(r);
		reorder = rb_ue(r);
		rb_ue(r);
	}
	bool bad = r->bad;
	free(r);
	if (bad) return -1;
	return reorder > MAX_HELD - 1 ? MAX_HELD - 1 : (int)reorder;
}

/* The id of a parameter set (H.264 SPS 7 / PPS 8, HEVC VPS 32 / SPS 33 / PPS 34), -1 if unreadable. */
static int ps_id(uint32_t codec, uint8_t type, const uint8_t *nal, size_t len) {
	struct rbsp *r = malloc(sizeof(*r));
	if (!r) return -1;
	rbsp_init(r, nal, len);
	uint32_t id = 0;
	if (codec == VDEC_CODEC_H264) {
		rb_u(r, 8);
		if (type == 7) rb_u(r, 24);
		id = rb_ue(r);
	} else {
		rb_u(r, 16);
		if (type == 32) {
			id = rb_u(r, 4);
		} else if (type == 33) {
			rb_u(r, 4);
			uint32_t max_sub = rb_u(r, 3);
			rb_u(r, 1);
			hevc_skip_ptl(r, max_sub);
			id = rb_ue(r);
		} else {
			id = rb_ue(r);
		}
	}
	bool bad = r->bad || id > 255;
	free(r);
	return bad ? -1 : (int)id;
}

#endif
