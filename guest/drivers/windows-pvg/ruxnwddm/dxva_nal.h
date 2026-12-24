// SPDX-License-Identifier: MIT
// The short slice controls locate NAL units. Parameter sets travel as
// DXVA picture and matrix buffers, never on a trusted side channel.
#ifndef RUXN_DXVA_NAL_H
#define RUXN_DXVA_NAL_H
#include <stdbool.h>
#include <string.h>
#include "vdec_request.h"
#include "../../linux-pvg/vdec/va_compat.h"
#include "../../linux-pvg/vdec/kosm_vdec_bitstream.h"
#include "../../linux-pvg/vdec/kosm_vdec_slice.h"

#define DXVA_MAX_SLICES 1024u

static const uint8_t *dxva_nal(const uint8_t *data, uint32_t size, uint32_t at, uint32_t n,
			       uint32_t *end, size_t *len)
{
	if (!n || n > size || at < *end || at > size - n) return NULL;
	*end = at + n;
	*len = n;
	const uint8_t *nal = nal_without_start_code(data + at, len);
	if (!*len || (nal[0] & 0x80)) return NULL;
	// Each short slice control describes one escaped NAL. A second
	// start code would let the stream replace our synthesized headers.
	for (size_t i = 2; i < *len; ++i)
		if (nal[i] == 1 && !nal[i - 1] && !nal[i - 2]) return NULL;
	return nal;
}

static void dxva_append(struct bs_writer *au, const uint8_t *nal, size_t len)
{
	static const uint8_t prefix[] = {0, 0, 0, 1};
	bs_put_raw_bytes(au, prefix, sizeof(prefix));
	bs_put_raw_bytes(au, nal, len);
}

// In H.264 nextScale == 0 ends a scaling list. Sending the remaining
// deltas would make them part of the next PPS field. Only inspect the
// lists in use. DXVA gives scan order and the writer takes raster order.
static bool dxva_h264_matrix(VAIQMatrixBufferH264 *iq, const DXVA_Qmatrix_H264 *q, bool transform_8x8)
{
	if (!q) return false;
	for (unsigned i = 0; i < 6; ++i) {
		for (unsigned j = 0; j < 16; ++j) {
			if (!q->bScalingLists4x4[i][j]) return false;
			iq->ScalingList4x4[i][kZigzag4x4[j]] = q->bScalingLists4x4[i][j];
		}
	}
	for (unsigned i = 0; i < 2; ++i) {
		for (unsigned j = 0; j < 64; ++j) {
			uint8_t scale = transform_8x8 ? q->bScalingLists8x8[i][j] : 16;
			if (!scale) return false;
			iq->ScalingList8x8[i][kZigzag8x8[j]] = scale;
		}
	}
	return true;
}

static bool dxva_h264_build(struct bs_writer *au, const DXVA_PicParams_H264 *d, const DXVA_Qmatrix_H264 *q,
			    const DXVA_Slice_H264_Short *slices, uint32_t count,
			    const uint8_t *bits, uint32_t size, uint32_t w, uint32_t h)
{
	if (!count || count > DXVA_MAX_SLICES || !size || size > VDEC_MAX_AU ||
	    (d->wFrameWidthInMbsMinus1 + 1u) * 16 > w || (d->wFrameHeightInMbsMinus1 + 1u) * 16 > h ||
	    d->chroma_format_idc != 1 || d->bit_depth_luma_minus8 || d->bit_depth_chroma_minus8 ||
	    !d->frame_mbs_only_flag || d->field_pic_flag || d->MbaffFrameFlag || d->num_slice_groups_minus1 ||
	    d->num_ref_frames > 16 || d->num_ref_idx_l0_active_minus1 > 31 || d->num_ref_idx_l1_active_minus1 > 31 ||
	    d->log2_max_frame_num_minus4 > 12 || d->log2_max_pic_order_cnt_lsb_minus4 > 12 ||
	    (d->pic_order_cnt_type != 0 && d->pic_order_cnt_type != 2)) return false;

	VAPictureParameterBufferH264 p = {0};
	p.picture_width_in_mbs_minus1 = d->wFrameWidthInMbsMinus1;
	p.picture_height_in_mbs_minus1 = d->wFrameHeightInMbsMinus1;
	p.num_ref_frames = d->num_ref_frames;
	p.pic_init_qp_minus26 = d->pic_init_qp_minus26;
	p.pic_init_qs_minus26 = d->pic_init_qs_minus26;
	p.chroma_qp_index_offset = d->chroma_qp_index_offset;
	p.second_chroma_qp_index_offset = d->second_chroma_qp_index_offset;
#define SEQ(field) p.seq_fields.bits.field = d->field
	SEQ(chroma_format_idc);
	SEQ(frame_mbs_only_flag);
	SEQ(log2_max_frame_num_minus4);
	SEQ(pic_order_cnt_type);
	SEQ(log2_max_pic_order_cnt_lsb_minus4);
	SEQ(direct_8x8_inference_flag);
#undef SEQ
#define PIC(field) p.pic_fields.bits.field = d->field
	PIC(weighted_pred_flag);
	PIC(weighted_bipred_idc);
	PIC(entropy_coding_mode_flag);
	PIC(pic_order_present_flag);
	PIC(deblocking_filter_control_present_flag);
	PIC(constrained_intra_pred_flag);
	PIC(redundant_pic_cnt_present_flag);
	PIC(transform_8x8_mode_flag);
#undef PIC

	VAIQMatrixBufferH264 iq;
	if (!dxva_h264_matrix(&iq, q, d->transform_8x8_mode_flag)) return false;

	uint32_t end = 0, pps = 0;
	for (uint32_t i = 0; i < count; ++i) {
		const DXVA_Slice_H264_Short *s = &slices[i];
		size_t len;
		const uint8_t *nal = dxva_nal(bits, size, s->BSNALunitDataLocation, s->SliceBytesInBuffer, &end, &len);
		struct slice_fix fix;
		if (!nal || s->wBadSliceChopping || !h264_slice_look(nal, len, &p, 0, 0, &fix)) return false;
		if (!i) {
			pps = fix.pps_id;
			synth_h264_sps_pps(au, au, VAProfileH264High, &p, &iq, pps,
					   d->num_ref_idx_l0_active_minus1, d->num_ref_idx_l1_active_minus1);
		} else if (pps != fix.pps_id) return false;
		dxva_append(au, nal, len);
		if (au->oom || au->len > VDEC_MAX_AU) return false;
	}
	return true;
}

#endif
