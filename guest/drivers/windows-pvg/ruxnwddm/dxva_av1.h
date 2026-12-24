// SPDX-License-Identifier: MIT
// Translate the picture into the input of the VA-API driver's OBU writer.
// va_compat supplies its plain C types, including on machines without libva.
#ifndef RUXN_DXVA_AV1_H
#define RUXN_DXVA_AV1_H

#include <stdbool.h>
#include <string.h>
#include "vdec_request.h"
#include "../../linux-pvg/vdec/va_compat.h"
#include "../../linux-pvg/vdec/kosm_vdec_writer.h"
#include "../../linux-pvg/vdec/kosm_vdec_av1.h"

#define DXVA_AV1_TILES 512u

struct dxva_av1 {
	struct kosm_av1 state;
	VADecPictureParameterBufferAV1 params;
	struct av1_tile tiles[DXVA_AV1_TILES];
};

static void dxva_grain(VAFilmGrainStructAV1 *g, const DXVA_PicParams_AV1 *d)
{
#define G(name) d->film_grain.name
#define F(name) g->film_grain_info_fields.bits.name
	F(apply_grain) = G(apply_grain);
	F(chroma_scaling_from_luma) = G(chroma_scaling_from_luma);
	F(grain_scaling_minus_8) = G(scaling_shift_minus8);
	F(ar_coeff_lag) = G(ar_coeff_lag);
	F(ar_coeff_shift_minus_6) = G(ar_coeff_shift_minus6);
	F(grain_scale_shift) = G(grain_scale_shift);
	F(overlap_flag) = G(overlap_flag);
	F(clip_to_restricted_range) = G(clip_to_restricted_range);
	g->grain_seed = G(grain_seed);
	g->num_y_points = G(num_y_points);
	g->num_cb_points = G(num_cb_points);
	g->num_cr_points = G(num_cr_points);
	for (int i = 0; i < 14; i++) {
		g->point_y_value[i] = G(scaling_points_y[i][0]);
		g->point_y_scaling[i] = G(scaling_points_y[i][1]);
	}
	for (int i = 0; i < 10; i++) {
		g->point_cb_value[i] = G(scaling_points_cb[i][0]);
		g->point_cb_scaling[i] = G(scaling_points_cb[i][1]);
		g->point_cr_value[i] = G(scaling_points_cr[i][0]);
		g->point_cr_scaling[i] = G(scaling_points_cr[i][1]);
	}
	for (int i = 0; i < 24; i++) g->ar_coeffs_y[i] = (int8_t)(G(ar_coeffs_y[i]) - 128);
	for (int i = 0; i < 25; i++) {
		g->ar_coeffs_cb[i] = (int8_t)(G(ar_coeffs_cb[i]) - 128);
		g->ar_coeffs_cr[i] = (int8_t)(G(ar_coeffs_cr[i]) - 128);
	}
	g->cb_mult = G(cb_mult);
	g->cb_luma_mult = G(cb_luma_mult);
	g->cb_offset = G(cb_offset);
	g->cr_mult = G(cr_mult);
	g->cr_luma_mult = G(cr_luma_mult);
	g->cr_offset = G(cr_offset);
#undef G
#undef F
}

// DXVA gives the superblock spans, but no uniform_tile_spacing_flag.
// AV1 divides by a power of two, rounding up and shortening the last
// tile. A short last tile may even reduce the number of tiles.
static bool dxva_uniform_tiles(uint32_t sbs, uint32_t count, const uint16_t *minus_1)
{
	uint32_t log2 = av1_log2_up(1, count);
	uint32_t span = (sbs + (1u << log2) - 1) >> log2;
	if ((sbs + span - 1) / span != count) return false;
	for (uint32_t i = 0; i + 1 < count; i++)
		if (minus_1[i] + 1u != span) return false;
	return true;
}

static bool dxva_av1_params(VADecPictureParameterBufferAV1 *p, const DXVA_PicParams_AV1 *d, bool ten_bit)
{
	if (d->seq_profile || d->bitdepth != (ten_bit ? 10 : 8) || d->format.mono_chrome ||
	    !d->format.subsampling_x || !d->format.subsampling_y || d->order_hint_bits > 8 ||
	    d->CurrPicTextureIndex == 0xff || !video_size(d->max_width, d->max_height) ||
	    !d->width || d->width > d->max_width || !d->height || d->height > d->max_height ||
	    !d->tiles.cols || d->tiles.cols > 64 || !d->tiles.rows || d->tiles.rows > 64)
		return false;

	memset(p, 0, sizeof(*p));
	p->bit_depth_idx = ten_bit ? 1 : 0;
	p->frame_width_minus1 = (uint16_t)(d->width - 1);
	p->frame_height_minus1 = (uint16_t)(d->height - 1);
	p->matrix_coefficients = 2;
	p->superres_scale_denominator = d->superres_denom;
	p->tile_cols = d->tiles.cols;
	p->tile_rows = d->tiles.rows;
	p->context_update_tile_id = d->tiles.context_update_id;
	// The writer derives the last size from the frame.
	for (int i = 0; i + 1 < p->tile_cols; i++) {
		if (!d->tiles.widths[i]) return false;
		p->width_in_sbs_minus_1[i] = d->tiles.widths[i] - 1;
	}
	for (int i = 0; i + 1 < p->tile_rows; i++) {
		if (!d->tiles.heights[i]) return false;
		p->height_in_sbs_minus_1[i] = d->tiles.heights[i] - 1;
	}
#define S(name) p->seq_info_fields.fields.name
#define P(name) p->pic_info_fields.bits.name
#define M(name) p->mode_control_fields.bits.name
	S(use_128x128_superblock) = d->coding.use_128x128_superblock;
	S(enable_filter_intra) = d->coding.filter_intra;
	S(enable_intra_edge_filter) = d->coding.intra_edge_filter;
	S(enable_interintra_compound) = d->coding.interintra_compound;
	S(enable_masked_compound) = d->coding.masked_compound;
	S(enable_dual_filter) = d->coding.dual_filter;
	S(enable_order_hint) = d->order_hint_bits != 0;
	S(enable_jnt_comp) = d->coding.jnt_comp;
	S(enable_cdef) = d->coding.cdef;
	S(subsampling_x) = S(subsampling_y) = 1;
	S(film_grain_params_present) = d->coding.film_grain;
	P(frame_type) = d->format.frame_type;
	P(show_frame) = d->format.show_frame;
	P(showable_frame) = d->format.showable_frame;
	P(disable_cdf_update) = d->coding.disable_cdf_update;
	P(allow_screen_content_tools) = d->coding.screen_content_tools;
	P(force_integer_mv) = d->coding.integer_mv;
	P(allow_intrabc) = d->coding.intrabc;
	P(use_superres) = d->coding.superres;
	uint32_t width = d->width, sb = S(use_128x128_superblock) ? 128 : 64;
	if (P(use_superres)) {
		if (d->superres_denom < 9 || d->superres_denom > 16) return false;
		width = (width * 8 + d->superres_denom / 2) / d->superres_denom;
	}
	P(uniform_tile_spacing_flag) =
		dxva_uniform_tiles((width + sb - 1) / sb, p->tile_cols, p->width_in_sbs_minus_1) &&
		dxva_uniform_tiles((d->height + sb - 1) / sb, p->tile_rows, p->height_in_sbs_minus_1);
	P(allow_high_precision_mv) = d->coding.high_precision_mv;
	P(is_motion_mode_switchable) = d->coding.switchable_motion_mode;
	P(use_ref_frame_mvs) = d->coding.use_ref_frame_mvs;
	P(disable_frame_end_update_cdf) = d->coding.disable_frame_end_update_cdf;
	P(allow_warped_motion) = d->coding.warped_motion;
	M(delta_q_present_flag) = d->quantization.delta_q_present;
	M(log2_delta_q_res) = d->quantization.delta_q_res;
	M(delta_lf_present_flag) = d->loop_filter.delta_lf_present;
	M(log2_delta_lf_res) = d->loop_filter.delta_lf_res;
	M(delta_lf_multi) = d->loop_filter.delta_lf_multi;
	M(tx_mode) = d->coding.tx_mode;
	M(reference_select) = d->coding.reference_mode;
	M(reduced_tx_set_used) = d->coding.reduced_tx_set;
	M(skip_mode_present) = d->coding.skip_mode;
#undef S
#undef P
#undef M

	// Texture 0 is valid. In the writer 0 means no picture.
	p->current_frame = d->CurrPicTextureIndex + 1u;
	p->order_hint_bits_minus_1 = d->order_hint_bits ? d->order_hint_bits - 1 : 0;
	p->primary_ref_frame = d->primary_ref_frame;
	p->order_hint = d->order_hint;
	for (int i = 0; i < 8; i++) {
		uint8_t index = d->RefFrameMapTextureIndex[i];
		p->ref_frame_map[i] = index == 0xff ? 0 : index + 1u;
	}
	for (int i = 0; i < 7; i++) {
		p->ref_frame_idx[i] = d->frame_refs[i].Index;
		p->wm[i].wmtype = (VAAV1TransformationType)d->frame_refs[i].wmtype;
		memcpy(p->wm[i].wmmat, d->frame_refs[i].wmmat, sizeof(d->frame_refs[i].wmmat));
	}
	p->interp_filter = d->interp_filter;
	p->filter_level[0] = d->loop_filter.filter_level[0];
	p->filter_level[1] = d->loop_filter.filter_level[1];
	p->filter_level_u = d->loop_filter.filter_level_u;
	p->filter_level_v = d->loop_filter.filter_level_v;
	p->loop_filter_info_fields.bits.sharpness_level = d->loop_filter.sharpness_level;
	p->loop_filter_info_fields.bits.mode_ref_delta_enabled = d->loop_filter.mode_ref_delta_enabled;
	p->loop_filter_info_fields.bits.mode_ref_delta_update = d->loop_filter.mode_ref_delta_update;
	memcpy(p->ref_deltas, d->loop_filter.ref_deltas, sizeof(p->ref_deltas));
	memcpy(p->mode_deltas, d->loop_filter.mode_deltas, sizeof(p->mode_deltas));
	const uint8_t *lr = d->loop_filter.frame_restoration_type;
	if (lr[0] > 3 || lr[1] > 3 || lr[2] > 3) return false;
	if (lr[0] || lr[1] || lr[2]) {
		uint32_t y = d->loop_filter.log2_restoration_unit_size[0];
		uint32_t uv = d->loop_filter.log2_restoration_unit_size[lr[1] ? 1 : 2];
		if (y < 6 || y > 8 || ((lr[1] || lr[2]) && (uv > y || uv + 1 < y))) return false;
		p->loop_restoration_fields.bits.yframe_restoration_type = lr[0];
		p->loop_restoration_fields.bits.cbframe_restoration_type = lr[1];
		p->loop_restoration_fields.bits.crframe_restoration_type = lr[2];
		p->loop_restoration_fields.bits.lr_unit_shift = y - 6;
		p->loop_restoration_fields.bits.lr_uv_shift = y != uv;
	}
	p->base_qindex = d->quantization.base_qindex;
	p->y_dc_delta_q = d->quantization.y_dc_delta_q;
	p->u_dc_delta_q = d->quantization.u_dc_delta_q;
	p->u_ac_delta_q = d->quantization.u_ac_delta_q;
	p->v_dc_delta_q = d->quantization.v_dc_delta_q;
	p->v_ac_delta_q = d->quantization.v_ac_delta_q;
	p->qmatrix_fields.bits.using_qmatrix = d->quantization.qm_y != 0xff;
	p->qmatrix_fields.bits.qm_y = d->quantization.qm_y;
	p->qmatrix_fields.bits.qm_u = d->quantization.qm_u;
	p->qmatrix_fields.bits.qm_v = d->quantization.qm_v;
	p->cdef_damping_minus_3 = d->cdef.damping;
	p->cdef_bits = d->cdef.bits;
	for (int i = 0; i < 8; i++) {
		p->cdef_y_strengths[i] = (d->cdef.y_strengths[i].primary << 2) | d->cdef.y_strengths[i].secondary;
		p->cdef_uv_strengths[i] = (d->cdef.uv_strengths[i].primary << 2) | d->cdef.uv_strengths[i].secondary;
		p->seg_info.feature_mask[i] = d->segmentation.feature_mask[i].mask;
	}
	p->seg_info.segment_info_fields.bits.enabled = d->segmentation.enabled;
	p->seg_info.segment_info_fields.bits.update_map = d->segmentation.update_map;
	p->seg_info.segment_info_fields.bits.update_data = d->segmentation.update_data;
	p->seg_info.segment_info_fields.bits.temporal_update = d->segmentation.temporal_update;
	memcpy(p->seg_info.feature_data, d->segmentation.feature_data, sizeof(p->seg_info.feature_data));
	dxva_grain(&p->film_grain_info, d);
	return av1_fits(p, ten_bit);
}

static bool dxva_av1_build(struct dxva_av1 *a, struct bs_writer *au, const DXVA_PicParams_AV1 *d,
			   const DXVA_Tile_AV1 *s, uint32_t count, const uint8_t *bits, uint32_t size,
			   uint32_t w, uint32_t h, bool ten_bit)
{
	if (count > DXVA_AV1_TILES || size > VDEC_MAX_AU || d->width > w || d->height > h ||
	    count != (uint32_t)d->tiles.cols * d->tiles.rows || !dxva_av1_params(&a->params, d, ten_bit))
		return false;
	uint32_t end = 0;
	for (uint32_t i = 0; i < count; ++i) {
		if (s[i].row != i / d->tiles.cols || s[i].column != i % d->tiles.cols ||
		    !s[i].DataSize || s[i].DataOffset < end || s[i].DataOffset > size ||
		    s[i].DataSize > size - s[i].DataOffset) return false;
		end = s[i].DataOffset + s[i].DataSize;
		a->tiles[i] = (struct av1_tile){ bits + s[i].DataOffset, s[i].DataSize };
	}
	return av1_build(au, &a->state, &a->params, d->max_width, d->max_height, a->tiles, count) &&
	       au->len && au->len <= VDEC_MAX_AU;
}

#endif
