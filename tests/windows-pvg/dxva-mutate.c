// SPDX-License-Identifier: MIT
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "dxva-types.h"
#include "../../guest/drivers/windows-pvg/ruxnwddm/dxva_vp9.h"
#include "../../guest/drivers/windows-pvg/ruxnwddm/dxva_av1.h"
#include "../../guest/drivers/windows-pvg/ruxnwddm/dxva_hevc.h"
#include "../../mac/vdec/vdec_av1.h"

static uint32_t seed = 0x34654387u;
static uint32_t random_word(void)
{
	seed ^= seed << 13;
	seed ^= seed >> 17;
	seed ^= seed << 5;
	return seed;
}

static void mutate(void *data, size_t size)
{
	uint8_t *bytes = data;
	for (unsigned n = random_word() % 20; n; n--)
		bytes[random_word() % size] ^= (uint8_t)random_word();
}

static void test_av1_grid(DXVA_PicParams_AV1 d)
{
	static struct dxva_av1 a;
	struct bs_writer au = {0};
	uint8_t data[4] = {0};
	DXVA_Tile_AV1 tiles[4];
	for (int i = 0; i < 4; i++)
		tiles[i] = (DXVA_Tile_AV1){ .row = i / 2, .column = i % 2, .DataOffset = i, .DataSize = 1 };
	d.width = d.max_width = 7680;
	d.height = d.max_height = 4320;
	d.tiles.cols = d.tiles.rows = 2;
	for (int large = 0; large < 2; large++) {
		d.coding.use_128x128_superblock = large;
		d.tiles.widths[0] = 60 >> large;
		d.tiles.heights[0] = 34 >> large;
		assert(dxva_av1_build(&a, &au, &d, tiles, 4, data, sizeof(data), 7680, 4320, false));
		assert(a.params.pic_info_fields.bits.uniform_tile_spacing_flag);
		bs_free(&au);
		av1_forget(&a.state);
	}
	d.coding.superres = 1;
	d.superres_denom = 16;
	d.tiles.widths[0] = 15;
	assert(dxva_av1_params(&a.params, &d, false) && a.params.pic_info_fields.bits.uniform_tile_spacing_flag);
	d.tiles.heights[0]--;
	assert(dxva_av1_params(&a.params, &d, false) && !a.params.pic_info_fields.bits.uniform_tile_spacing_flag);
	// Five superblocks split into 2, 2 and 1.
	assert(dxva_uniform_tiles(5, 3, (uint16_t[]){1, 1}));
	assert(!dxva_uniform_tiles(5, 3, (uint16_t[]){1, 0}));
}

static void test_slice_boundaries(void)
{
	uint8_t bits[] = {0, 0, 1, 0x65, 0, 0, 3, 1, 0, 0, 0, 1, 0x67};
	uint32_t end = 0;
	size_t len;
	assert(dxva_nal(bits, sizeof(bits), 0, 8, &end, &len) == bits + 3 && len == 5);
	assert(dxva_nal(bits, sizeof(bits), 8, 5, &end, &len) == bits + 12 && len == 1);
	end = 0;
	assert(!dxva_nal(bits, sizeof(bits), 0, sizeof(bits), &end, &len));
	// HEVC slice header followed by three-byte start code at the very end.
	bits[3] = 2;
	bits[4] = 1;
	end = 0;
	assert(!dxva_nal(bits, sizeof(bits), 3, 9, &end, &len));
}

static void test_parameter_sets(void)
{
	VAIQMatrixBufferH264 iq;
	DXVA_Qmatrix_H264 q;
	memset(&q, 16, sizeof(q));
	assert(dxva_h264_matrix(&iq, &q, true));
	q.bScalingLists8x8[1][22] = 0;
	assert(!dxva_h264_matrix(&iq, &q, true));
	assert(dxva_h264_matrix(&iq, &q, false));
	q.bScalingLists4x4[4][0] = 0;
	assert(!dxva_h264_matrix(&iq, &q, false));

	VAIQMatrixBufferHEVC hiq;
	DXVA_Qmatrix_HEVC hq;
	memset(&hq, 16, sizeof(hq));
	assert(hevc_matrix(&hiq, &hq));
	for (size_t j = 0; j < sizeof(hq); ++j) {
		((uint8_t *)&hq)[j] = 0;
		assert(!hevc_matrix(&hiq, &hq));
		((uint8_t *)&hq)[j] = 16;
	}

	struct bs_writer w = {0};
	VAPictureParameterBufferHEVC p = {0};
	p.ReferenceFrames[0].pic_order_cnt = -3;
	p.ReferenceFrames[1].pic_order_cnt = 3;
	assert(hevc_put_ref_pic_set(&w, &p));
	bs_free(&w);
	p.ReferenceFrames[2].pic_order_cnt = -3;
	assert(!hevc_put_ref_pic_set(&w, &p));
	p.ReferenceFrames[2].pic_order_cnt = 3;
	assert(!hevc_put_ref_pic_set(&w, &p));
	assert(!w.len && !w.bit_pos);
	bs_free(&w);
}

static void test_10bit_mismatch(DXVA_PicParams_AV1 av1_key)
{
	// VP9: profile 0 (0x80) only on 8-bit, profile 2 (0x90) with depth 2 only on 10-bit.
	uint8_t vp9_p0[16] = { 0x82, 0x49, 0x83, 0x42 };
	uint8_t vp9_p2[16] = { 0x92, 0x49, 0x83, 0x42 };
	DXVA_PicParams_VP9 vp0 = { .width = 128, .height = 96, .profile = 0 };
	DXVA_PicParams_VP9 vp2 = { .width = 128, .height = 96, .profile = 2,
				   .BitDepthMinus8Luma = 2, .BitDepthMinus8Chroma = 2 };
	DXVA_Slice_VPx_Short vs = { .SliceBytesInBuffer = sizeof(vp9_p0) };
	const uint8_t *unit = NULL;
	uint32_t len = 0;
	assert(dxva_vp9(&vp0, &vs, vp9_p0, sizeof(vp9_p0), 128, 96, 0, &unit, &len) && len == 16);
	assert(!dxva_vp9(&vp0, &vs, vp9_p0, sizeof(vp9_p0), 128, 96, 1, &unit, &len));
	assert(dxva_vp9(&vp2, &vs, vp9_p2, sizeof(vp9_p2), 128, 96, 1, &unit, &len) && len == 16);
	assert(!dxva_vp9(&vp2, &vs, vp9_p2, sizeof(vp9_p2), 128, 96, 0, &unit, &len));
	// Reject header/profile/depth mismatches and 12-bit profile 2.
	assert(!dxva_vp9(&vp2, &vs, vp9_p0, sizeof(vp9_p0), 128, 96, 1, &unit, &len));
	assert(!dxva_vp9(&vp0, &vs, vp9_p2, sizeof(vp9_p2), 128, 96, 0, &unit, &len));
	vp2.BitDepthMinus8Chroma = 0;
	assert(!dxva_vp9(&vp2, &vs, vp9_p2, sizeof(vp9_p2), 128, 96, 1, &unit, &len));
	vp2.BitDepthMinus8Luma = vp2.BitDepthMinus8Chroma = 4; // 12-bit
	assert(!dxva_vp9(&vp2, &vs, vp9_p2, sizeof(vp9_p2), 128, 96, 1, &unit, &len));
	// Superframe unpadding works for profile 2 (0x90) and refuses profile 0 frames inside it.
	vp2.BitDepthMinus8Luma = vp2.BitDepthMinus8Chroma = 2;
	uint8_t sf_p2[16] = { 0x92, 1, 2, 0x96, 3, 4, 0xc1, 3, 3, 0xc1, 0, 0, 0, 0, 0, 0 };
	assert(dxva_vp9(&vp2, &vs, sf_p2, sizeof(sf_p2), 128, 96, 1, &unit, &len) && len == 10);
	sf_p2[3] = 0x86; // second frame has profile 0 marker: must not strip padding
	assert(dxva_vp9(&vp2, &vs, sf_p2, sizeof(sf_p2), 128, 96, 1, &unit, &len) && len == 16);

	// AV1: bitdepth must match 8 vs 10 and synthesize matching sequence header OBU.
	static struct dxva_av1 a;
	struct bs_writer au = {0};
	uint8_t payload[16] = {0};
	DXVA_Tile_AV1 tile = { .DataSize = sizeof(payload) };
	struct av1_obu seq_obu, frame_obus[AV1_MAX_FRAMES];
	struct av1_sequence seq;
	struct av1_slots slots = {0};
	bool shown = false;
	av1_key.bitdepth = 8;
	assert(dxva_av1_build(&a, &au, &av1_key, &tile, 1, payload, sizeof(payload), 128, 96, false));
	assert(av1_unit_read(au.buf, au.len, &seq_obu, frame_obus, false) == 1);
	assert(av1_sequence_read(seq_obu.payload, seq_obu.payload_len, &seq) && seq.bits == 8);
	assert(av1_frame_read(&frame_obus[0], &seq, &slots, &shown) && shown);
	bs_free(&au);
	av1_forget(&a.state);
	assert(!dxva_av1_build(&a, &au, &av1_key, &tile, 1, payload, sizeof(payload), 128, 96, true));
	bs_free(&au);
	av1_key.bitdepth = 10;
	assert(!dxva_av1_build(&a, &au, &av1_key, &tile, 1, payload, sizeof(payload), 128, 96, false));
	bs_free(&au);
	assert(dxva_av1_build(&a, &au, &av1_key, &tile, 1, payload, sizeof(payload), 128, 96, true));
	assert(av1_unit_read(au.buf, au.len, &seq_obu, frame_obus, false) == 1);
	assert(av1_sequence_read(seq_obu.payload, seq_obu.payload_len, &seq) && seq.bits == 10);
	slots = (struct av1_slots){0};
	assert(av1_frame_read(&frame_obus[0], &seq, &slots, &shown) && shown);
	bs_free(&au);
	av1_forget(&a.state);
	av1_key.bitdepth = 12;
	assert(!dxva_av1_build(&a, &au, &av1_key, &tile, 1, payload, sizeof(payload), 128, 96, true));
	bs_free(&au);

	// HEVC: Main (depth 0 -> profile_idc 1) vs Main10 (depth 2 -> profile_idc 2).
	DXVA_PicParams_HEVC hevc = {0};
	hevc.chroma_format_idc = 1;
	hevc.PicWidthInMinCbsY = 16;
	hevc.PicHeightInMinCbsY = 12;
	hevc.log2_diff_max_min_luma_coding_block_size = 3;
	uint8_t hbits[16] = { 0, 0, 1, 0x26, 0x01, 0xaf, 0x08 }; // IDR_W_RADL slice header
	DXVA_Slice_HEVC_Short hs = { .SliceBytesInBuffer = 7 };
	assert(dxva_hevc_build(&au, &hevc, NULL, &hs, 1, hbits, sizeof(hbits), 128, 96, false));
	// Annex-B start code (4) + VPS hdr (2) + vps_id/base/layers/sublayers/nesting/0xffff (4) + general_profile_idc byte
	assert(au.len > 11 && au.buf[4] == 0x40 && (au.buf[10] & 0x1fu) == 1u);
	bs_free(&au);
	assert(!dxva_hevc_build(&au, &hevc, NULL, &hs, 1, hbits, sizeof(hbits), 128, 96, true));
	bs_free(&au);
	hevc.bit_depth_luma_minus8 = 2;
	assert(!dxva_hevc_build(&au, &hevc, NULL, &hs, 1, hbits, sizeof(hbits), 128, 96, true));
	bs_free(&au);
	hevc.bit_depth_chroma_minus8 = 2;
	assert(!dxva_hevc_build(&au, &hevc, NULL, &hs, 1, hbits, sizeof(hbits), 128, 96, false));
	bs_free(&au);
	VAPictureParameterBufferHEVC hp = {0};
	assert(hevc_params(&hp, &hevc, 128, 96, true) &&
	       hp.bit_depth_luma_minus8 == 2 && hp.bit_depth_chroma_minus8 == 2);
	assert(dxva_hevc_build(&au, &hevc, NULL, &hs, 1, hbits, sizeof(hbits), 128, 96, true));
	assert(au.len > 11 && au.buf[4] == 0x40 && (au.buf[10] & 0x1fu) == 2u);
	bs_free(&au);
	hevc.bit_depth_luma_minus8 = hevc.bit_depth_chroma_minus8 = 4;
	assert(!dxva_hevc_build(&au, &hevc, NULL, &hs, 1, hbits, sizeof(hbits), 128, 96, true));
	bs_free(&au);
}

int main(void)
{
	static struct dxva_av1 a;
	uint8_t bits[256] = {0x82};
	DXVA_PicParams_AV1 key = {0};
	key.width = key.max_width = 128;
	key.height = key.max_height = 96;
	key.bitdepth = 8;
	key.format.show_frame = key.format.subsampling_x = key.format.subsampling_y = 1;
	key.tiles.cols = key.tiles.rows = 1;
	key.tiles.widths[0] = key.tiles.heights[0] = 2;
	key.order_hint_bits = 7;
	key.primary_ref_frame = 7;
	key.quantization.base_qindex = 80;
	key.quantization.qm_y = 255;
	key.coding.tx_mode = 2;
	key.superres_denom = 8;
	test_av1_grid(key);
	test_slice_boundaries();
	test_parameter_sets();
	test_10bit_mismatch(key);
	unsigned written = 0, written10 = 0;
	for (int i = 0; i < 250000; i++) {
		bool ten = (i & 8) != 0;
		DXVA_PicParams_VP9 p = { .width = 128, .height = 96, .profile = ten ? 2 : 0,
					 .BitDepthMinus8Luma = ten ? 2 : 0, .BitDepthMinus8Chroma = ten ? 2 : 0 };
		DXVA_Slice_VPx_Short s = { .SliceBytesInBuffer = sizeof(bits) };
		const uint8_t *unit;
		uint32_t len;
		mutate(&p, sizeof(p));
		mutate(&s, sizeof(s));
		mutate(bits, sizeof(bits));
		if (dxva_vp9(&p, &s, bits, sizeof(bits), 128, 96, ten, &unit, &len))
			assert(unit >= bits && len && unit + len <= bits + sizeof(bits));
		DXVA_PicParams_AV1 d = key;
		d.bitdepth = ten ? 10 : 8;
		DXVA_Tile_AV1 tiles[4] = { { .DataSize = sizeof(bits) } };
		if (i & 1) {
			d.format.frame_type = 1;
			d.CurrPicTextureIndex = 1;
			d.frame_refs[i % 7].wmtype = 3;
			d.frame_refs[i % 7].wmmat[2] = INT32_MIN;
		}
		if (i % 3 == 0) {
			d.tiles.cols = d.tiles.rows = 2;
			d.tiles.widths[0] = d.tiles.heights[0] = 1;
			for (int j = 0; j < 4; ++j)
				tiles[j] = (DXVA_Tile_AV1){ .row = j / 2, .column = j % 2, .DataOffset = j * 64, .DataSize = 64 };
		}
		if (i % 5 == 0) d.coding.film_grain = d.film_grain.apply_grain = 1;
		mutate(&d, sizeof(d));
		if (i % 4) mutate(tiles, sizeof(tiles));
		struct bs_writer au = {0};
		if (dxva_av1_build(&a, &au, &d, tiles, i % 3 ? 1 : 4, bits, sizeof(bits), 128, 96, ten)) {
			if (ten) written10++; else written++;
		} else av1_forget(&a.state);
		bs_free(&au);
		DXVA_PicParams_H264 h264 = {0};
		DXVA_Qmatrix_H264 m;
		DXVA_Slice_H264_Short slice = { .SliceBytesInBuffer = sizeof(bits) };
		memset(&m, 16, sizeof(m));
		h264.frame_mbs_only_flag = h264.chroma_format_idc = 1;
		h264.wFrameWidthInMbsMinus1 = 7;
		h264.wFrameHeightInMbsMinus1 = 5;
		mutate(&m, sizeof(m));
		mutate(&h264, offsetof(DXVA_PicParams_H264, SliceGroupMap));
		if (i & 1) mutate(&slice, sizeof(slice));
		bits[0] = (i & 2) ? 0x65 : 0x41;
		dxva_h264_build(&au, &h264, &m, &slice, 1, bits, sizeof(bits), 128, 96);
		bs_free(&au);
		DXVA_PicParams_HEVC hevc = {0};
		DXVA_Qmatrix_HEVC iq;
		DXVA_Slice_HEVC_Short hs = { .SliceBytesInBuffer = sizeof(bits) };
		memset(&iq, 16, sizeof(iq));
		hevc.chroma_format_idc = 1;
		hevc.PicWidthInMinCbsY = 16;
		hevc.PicHeightInMinCbsY = 12;
		hevc.log2_diff_max_min_luma_coding_block_size = 3;
		hevc.bit_depth_luma_minus8 = hevc.bit_depth_chroma_minus8 = ten ? 2 : 0;
		hevc.num_short_term_ref_pic_sets = i & 1;
		hevc.scaling_list_enabled_flag = (i >> 1) & 1;
		hevc.weighted_pred_flag = hevc.weighted_bipred_flag = 1;
		hevc.sample_adaptive_offset_enabled_flag = hevc.sps_temporal_mvp_enabled_flag = 1;
		memset(hevc.RefPicSetStCurrBefore, 0xff, 8);
		memset(hevc.RefPicSetStCurrAfter, 0xff, 8);
		memset(hevc.RefPicSetLtCurr, 0xff, 8);
		hevc.RefPicSetStCurrBefore[0] = 0;
		hevc.PicOrderCntValList[0] = -1;
		if (i & 4) mutate(&hs, sizeof(hs));
		mutate(&hevc, sizeof(hevc));
		mutate(&iq, sizeof(iq));
		bits[0] = 2;
		bits[1] = 1;
		if (i % 3) bits[2] = 0xd0;
		dxva_hevc_build(&au, &hevc, &iq, &hs, 1, bits, sizeof(bits), 128, 96, ten);
		bs_free(&au);
		bits[0] = ten ? 0x92 : 0x82;
	}
	av1_forget(&a.state);
	assert(written > 500 && written10 > 500);
	printf("250000 VP9, AV1, H.264 and HEVC (8/10-bit) mutations, %u 8-bit and %u 10-bit AV1 units written\n",
	       written, written10);
}
