// SPDX-License-Identifier: MIT
#ifndef RUXN_DXVA_HEVC_H
#define RUXN_DXVA_HEVC_H

#include "dxva_nal.h"

static void hevc_weights(struct bs_reader *r, uint32_t count)
{
	uint32_t luma = br_u(r, count), chroma = br_u(r, count);
	for (uint32_t i = count; i; --i) {
		if ((luma >> (i - 1)) & 1u) {
			br_ue(r);
			br_ue(r);
		}
		if ((chroma >> (i - 1)) & 1u)
			for (int k = 0; k < 4; ++k) br_ue(r);
	}
}

// Unlike VA-API, a DXVA short control does not locate the first byte
// of CABAC data. Walk the rest of the Main slice header only if its
// reference set needs rewriting. Signed and unsigned Golomb codes have
// the same length.
static size_t hevc_data_byte(const DXVA_PicParams_HEVC *d, const struct slice_fix *fix,
			     const uint8_t *plain, size_t n, unsigned current)
{
	struct bs_reader r = { .buf = plain, .bits = n * 8, .pos = fix->cut_end };
	if (fix->hevc_type > 2 || r.pos > r.bits) return 0;
	if (d->long_term_ref_pics_present_flag) {
		uint32_t refs = br_ue(&r);
		if (refs > 15 || d->num_long_term_ref_pics_sps) return 0;
		for (uint32_t i = 0; i < refs; ++i) {
			br_u(&r, d->log2_max_pic_order_cnt_lsb_minus4 + 4);
			br_u(&r, 1);
			if (br_u(&r, 1)) br_ue(&r);
		}
	}
	bool temporal = d->sps_temporal_mvp_enabled_flag && br_u(&r, 1);
	bool sao = d->sample_adaptive_offset_enabled_flag && br_u(&r, 2);
	if (fix->hevc_type != 2) {
		bool b = !fix->hevc_type;
		uint32_t l0 = d->num_ref_idx_l0_default_active_minus1;
		uint32_t l1 = d->num_ref_idx_l1_default_active_minus1;
		if (br_u(&r, 1)) {
			l0 = br_ue(&r);
			if (b) l1 = br_ue(&r);
		}
		if (l0 >= 15 || l1 >= 15) return 0;
		if (d->lists_modification_present_flag && current > 1) {
			unsigned width = ceil_log2(current);
			if (br_u(&r, 1)) r.pos += width * (l0 + 1);
			if (b && br_u(&r, 1)) r.pos += width * (l1 + 1);
		}
		if (b) br_u(&r, 1);
		if (d->cabac_init_present_flag) br_u(&r, 1);
		if (temporal) {
			bool from_l0 = !b || br_u(&r, 1);
			if (from_l0 ? l0 : l1) br_ue(&r);
		}
		if (b ? d->weighted_bipred_flag : d->weighted_pred_flag) {
			br_ue(&r);
			br_ue(&r);
			hevc_weights(&r, l0 + 1);
			if (b) hevc_weights(&r, l1 + 1);
		}
		br_ue(&r);
	}
	br_ue(&r);
	if (d->pps_slice_chroma_qp_offsets_present_flag) {
		br_ue(&r);
		br_ue(&r);
	}
	bool disabled = d->pps_deblocking_filter_disabled_flag;
	if (d->deblocking_filter_override_enabled_flag && br_u(&r, 1)) {
		disabled = br_u(&r, 1);
		if (!disabled) {
			br_ue(&r);
			br_ue(&r);
		}
	}
	if (d->pps_loop_filter_across_slices_enabled_flag && (sao || !disabled)) br_u(&r, 1);
	if (d->tiles_enabled_flag || d->entropy_coding_sync_enabled_flag) {
		uint32_t entries = br_ue(&r);
		if (entries) {
			uint32_t width = br_ue(&r);
			if (width >= 32 || r.pos > r.bits || entries > (r.bits - r.pos) / (width + 1)) return 0;
			r.pos += entries * (width + 1);
		}
	}
	if (d->slice_segment_header_extension_present_flag) {
		uint32_t extra = br_ue(&r);
		if (extra > 256) return 0;
		r.pos += 8 * extra;
	}
	if (!br_u(&r, 1)) return 0;
	while (r.pos % 8 && !r.bad)
		if (br_u(&r, 1)) return 0;
	return r.bad || r.pos >= r.bits ? 0 : r.pos / 8;
}

static bool hevc_matrix(VAIQMatrixBufferHEVC *iq, const DXVA_Qmatrix_HEVC *q)
{
	// DXVA_Qmatrix_HEVC consists entirely of coefficients, including DC.
	for (size_t i = 0; i < sizeof(*q); ++i)
		if (!((const uint8_t *)q)[i]) return false;
	uint8_t scan4[16], scan8[64];
	hevc_diagonal_scan(scan4, 4);
	hevc_diagonal_scan(scan8, 8);
	for (unsigned i = 0; i < 6; ++i) {
		for (unsigned j = 0; j < 16; ++j) iq->ScalingList4x4[i][scan4[j]] = q->ucScalingLists0[i][j];
		for (unsigned j = 0; j < 64; ++j) {
			iq->ScalingList8x8[i][scan8[j]] = q->ucScalingLists1[i][j];
			iq->ScalingList16x16[i][scan8[j]] = q->ucScalingLists2[i][j];
			if (i < 2) iq->ScalingList32x32[i][scan8[j]] = q->ucScalingLists3[i][j];
		}
		iq->ScalingListDC16x16[i] = q->ucScalingListDCCoefSizeID2[i];
		if (i < 2) iq->ScalingListDC32x32[i] = q->ucScalingListDCCoefSizeID3[i];
	}
	return true;
}

static bool hevc_refs(VAPictureParameterBufferHEVC *p, const DXVA_PicParams_HEVC *d, unsigned *current)
{
	p->CurrPic.pic_order_cnt = d->CurrPicOrderCntVal;
	for (unsigned i = 0; i < 15; ++i) {
		VAPictureHEVC *ref = &p->ReferenceFrames[i];
		ref->picture_id = d->RefPicList[i].bPicEntry == 0xff ? VA_INVALID_SURFACE : d->RefPicList[i].Index7Bits;
		ref->pic_order_cnt = d->PicOrderCntValList[i];
		if (d->RefPicList[i].AssociatedFlag) ref->flags |= VA_PICTURE_HEVC_LONG_TERM_REFERENCE;
	}
	const uint8_t *sets[] = {d->RefPicSetStCurrBefore, d->RefPicSetStCurrAfter, d->RefPicSetLtCurr};
	const unsigned flags[] = {VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE, VA_PICTURE_HEVC_RPS_ST_CURR_AFTER,
				  VA_PICTURE_HEVC_RPS_LT_CURR};
	unsigned used = 0;
	for (unsigned i = 0; i < 3; ++i) {
		for (unsigned k = 0; k < 8; ++k) {
			unsigned id = sets[i][k];
			if (id == 0xff) continue;
			if (id >= 15 || p->ReferenceFrames[id].picture_id == VA_INVALID_SURFACE || (used & (1u << id)))
				return false;
			used |= 1u << id;
			p->ReferenceFrames[id].flags |= flags[i];
			++*current;
		}
	}
	return true;
}

static bool hevc_grid(uint16_t *out, const uint16_t *in, unsigned count, unsigned total, bool uniform)
{
	if (count >= total) return false;
	unsigned at = 0;
	for (unsigned i = 0; i < count; ++i) {
		unsigned next = uniform ? (i + 1) * total / (count + 1) : at + in[i] + 1;
		if (next <= at || next >= total) return false;
		out[i] = (uint16_t)(next - at - 1);
		at = next;
	}
	return true;
}

static bool hevc_params(VAPictureParameterBufferHEVC *p, const DXVA_PicParams_HEVC *d,
			uint32_t w, uint32_t h, bool ten_bit)
{
	unsigned log = d->log2_min_luma_coding_block_size_minus3 + 3;
	unsigned ctb = log + d->log2_diff_max_min_luma_coding_block_size;
	unsigned depth = ten_bit ? 2u : 0u;
	if (ctb > 6 || !d->PicWidthInMinCbsY || !d->PicHeightInMinCbsY ||
	    d->chroma_format_idc != 1 || d->separate_colour_plane_flag ||
	    d->bit_depth_luma_minus8 != depth || d->bit_depth_chroma_minus8 != depth ||
	    d->log2_max_pic_order_cnt_lsb_minus4 > 12 ||
	    d->num_ref_idx_l0_default_active_minus1 > 14 || d->num_ref_idx_l1_default_active_minus1 > 14 ||
	    d->sps_max_dec_pic_buffering_minus1 > 15 || d->num_short_term_ref_pic_sets > 64 ||
	    d->num_long_term_ref_pics_sps) return false;
	unsigned width = (unsigned)d->PicWidthInMinCbsY << log;
	unsigned height = (unsigned)d->PicHeightInMinCbsY << log;
	if (!video_size(width, height) || width > w || height > h) return false;
	p->pic_width_in_luma_samples = (uint16_t)width;
	p->pic_height_in_luma_samples = (uint16_t)height;
#define FIELD(name) p->name = d->name
	FIELD(bit_depth_luma_minus8);
	FIELD(bit_depth_chroma_minus8);
	FIELD(sps_max_dec_pic_buffering_minus1);
	FIELD(pcm_sample_bit_depth_luma_minus1);
	FIELD(pcm_sample_bit_depth_chroma_minus1);
	FIELD(log2_min_luma_coding_block_size_minus3);
	FIELD(log2_diff_max_min_luma_coding_block_size);
	FIELD(log2_min_transform_block_size_minus2);
	FIELD(log2_diff_max_min_transform_block_size);
	FIELD(log2_min_pcm_luma_coding_block_size_minus3);
	FIELD(log2_diff_max_min_pcm_luma_coding_block_size);
	FIELD(max_transform_hierarchy_depth_intra);
	FIELD(max_transform_hierarchy_depth_inter);
	FIELD(init_qp_minus26);
	FIELD(diff_cu_qp_delta_depth);
	FIELD(pps_cb_qp_offset);
	FIELD(pps_cr_qp_offset);
	FIELD(log2_parallel_merge_level_minus2);
	FIELD(log2_max_pic_order_cnt_lsb_minus4);
	FIELD(num_short_term_ref_pic_sets);
	FIELD(num_ref_idx_l0_default_active_minus1);
	FIELD(num_ref_idx_l1_default_active_minus1);
	FIELD(pps_beta_offset_div2);
	FIELD(pps_tc_offset_div2);
	FIELD(num_extra_slice_header_bits);
#undef FIELD
	p->st_rps_bits = d->wNumBitsForShortTermRPSInSlice;
#define PIC(name) p->pic_fields.bits.name = d->name
	PIC(chroma_format_idc);
	PIC(pcm_enabled_flag);
	PIC(scaling_list_enabled_flag);
	PIC(transform_skip_enabled_flag);
	PIC(amp_enabled_flag);
	PIC(strong_intra_smoothing_enabled_flag);
	PIC(sign_data_hiding_enabled_flag);
	PIC(constrained_intra_pred_flag);
	PIC(cu_qp_delta_enabled_flag);
	PIC(weighted_pred_flag);
	PIC(weighted_bipred_flag);
	PIC(transquant_bypass_enabled_flag);
	PIC(tiles_enabled_flag);
	PIC(entropy_coding_sync_enabled_flag);
	PIC(pps_loop_filter_across_slices_enabled_flag);
	PIC(loop_filter_across_tiles_enabled_flag);
	PIC(pcm_loop_filter_disabled_flag);
	PIC(NoPicReorderingFlag);
	PIC(NoBiPredFlag);
#undef PIC
#define SLICE(name) p->slice_parsing_fields.bits.name = d->name
	SLICE(lists_modification_present_flag);
	SLICE(long_term_ref_pics_present_flag);
	SLICE(sps_temporal_mvp_enabled_flag);
	SLICE(cabac_init_present_flag);
	SLICE(output_flag_present_flag);
	SLICE(dependent_slice_segments_enabled_flag);
	SLICE(pps_slice_chroma_qp_offsets_present_flag);
	SLICE(sample_adaptive_offset_enabled_flag);
	SLICE(deblocking_filter_override_enabled_flag);
	SLICE(slice_segment_header_extension_present_flag);
#undef SLICE
	p->slice_parsing_fields.bits.pps_disable_deblocking_filter_flag = d->pps_deblocking_filter_disabled_flag;
	if (d->tiles_enabled_flag) {
		unsigned columns = (width + (1u << ctb) - 1) >> ctb, rows = (height + (1u << ctb) - 1) >> ctb;
		p->num_tile_columns_minus1 = d->num_tile_columns_minus1;
		p->num_tile_rows_minus1 = d->num_tile_rows_minus1;
		if (p->num_tile_columns_minus1 > 19 || p->num_tile_rows_minus1 > 21 ||
		    !hevc_grid(p->column_width_minus1, d->column_width_minus1, p->num_tile_columns_minus1, columns,
			       d->uniform_spacing_flag) ||
		    !hevc_grid(p->row_height_minus1, d->row_height_minus1, p->num_tile_rows_minus1, rows,
			       d->uniform_spacing_flag)) return false;
	}
	return true;
}

static bool dxva_hevc_build(struct bs_writer *au, const DXVA_PicParams_HEVC *d, const DXVA_Qmatrix_HEVC *q,
			    const DXVA_Slice_HEVC_Short *slices, uint32_t count,
			    const uint8_t *bits, uint32_t size, uint32_t w, uint32_t h, bool ten_bit)
{
	VAPictureParameterBufferHEVC p = {0};
	VAIQMatrixBufferHEVC iq = {0};
	if (!count || count > DXVA_MAX_SLICES || !size || size > VDEC_MAX_AU || !hevc_params(&p, d, w, h, ten_bit))
		return false;
	if (d->scaling_list_enabled_flag && (!q || !hevc_matrix(&iq, q))) return false;
	unsigned current = 0;
	if (d->num_short_term_ref_pic_sets && !hevc_refs(&p, d, &current)) return false;
	uint32_t end = 0, pps = 0;
	for (uint32_t i = 0; i < count; ++i) {
		const DXVA_Slice_HEVC_Short *s = &slices[i];
		size_t len;
		const uint8_t *nal = dxva_nal(bits, size, s->BSNALunitDataLocation, s->SliceBytesInBuffer, &end, &len);
		struct slice_fix fix;
		if (!nal || s->wBadSliceChopping || !hevc_slice_look(nal, len, &p, &fix)) return false;
		if (!i) {
			pps = fix.pps_id;
			synth_hevc_vps_sps_pps(au, au, ten_bit ? VAProfileHEVCMain10 : VAProfileHEVCMain,
					       &p, &iq, pps);
		} else if (pps != fix.pps_id) return false;
		if (fix.rewrite) {
			uint8_t *plain = BS_REALLOC(NULL, len);
			if (!plain) return false;
			size_t n = nal_unescape(plain, len, nal, len);
			size_t offset = hevc_data_byte(d, &fix, plain, n, current);
			bool ok = offset && hevc_rewrite_plain(au, plain, n, &p, offset, &fix);
			BS_FREE(plain);
			if (!ok) return false;
		} else dxva_append(au, nal, len);
		if (au->oom || au->len > VDEC_MAX_AU) return false;
	}
	return true;
}
#endif
