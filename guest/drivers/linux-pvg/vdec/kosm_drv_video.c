/* SPDX-License-Identifier: MIT */
/*
 * kosm_drv_video.c — Linux VA-API hardware video decode driver for Kosmodrom
 * (kosm_drv_video.so).
 *
 * Zero-copy pipeline:
 *   VA-API app (mpv / FFmpeg / Firefox / Chromium / GStreamer)
 *     -> VAPictureParameterBuffer* + VASliceDataBuffer*
 *     -> Annex-B bitstream reconstruction (SPS/PPS/VPS + slice NALs)
 *     -> /dev/virtio-ports/com.ruxn.guesthouse.vdec (VDEC_OPEN_IOSURFACE)
 *     -> Mac guesthouse-vdec (VideoToolbox -> IOSurface -> Mach port)
 *     -> Mac guesthouse-pvg-host (vdec_import -> libkosm_host MTLTexture)
 *     -> 64-byte vdec_surface_meta reply (0 bytes of raw YUV over QEMU)
 *     -> vaExportSurfaceHandle (VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2)
 *        with pvg GEM/dma-buf handle + DRM_FORMAT_MOD_KOSM_VDEC(surface_handle)
 *     -> Fallback vaDeriveImage / vaGetImage via VDEC_CMD_READ_SURFACE on demand.
 */
#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

#ifdef KOSM_VDEC_USE_STUB_VA
#include "va_compat.h"
#else
#include <drm/drm.h>
#include <drm/drm_fourcc.h>
#include <va/va.h>
#include <va/va_backend.h>
#include <va/va_drmcommon.h>
#include <va/va_version.h>
#include "../uapi/pvg_drm.h"
#endif

#include "kosm_vdec_proto.h"

#ifndef VA_FOURCC_P010
#define VA_FOURCC_P010 0x30313050u
#endif
#ifndef DRM_FORMAT_GR1616
#define DRM_FORMAT_GR1616 0x32335247u
#endif
#ifndef DRM_FORMAT_R16
#define DRM_FORMAT_R16 0x20363152u
#endif

#define KOSM_VA_VENDOR        "Kosmodrom VideoToolbox Zero-Copy VA-API Driver 0.1"
#define KOSM_VA_MAX_CONFIGS   16
#define KOSM_VA_MAX_CONTEXTS  16
#define KOSM_VA_MAX_SURFACES  64
#define KOSM_VA_MAX_BUFFERS   256
#define KOSM_VA_MAX_IMAGES    32
#define KOSM_VA_MAX_SLICES    64

#define KOSM_VA_CONFIG_BASE   0x01000000u
#define KOSM_VA_CONTEXT_BASE  0x02000000u
#define KOSM_VA_SURFACE_BASE  0x04000000u
#define KOSM_VA_BUFFER_BASE   0x08000000u
#define KOSM_VA_IMAGE_BASE    0x0a000000u

/* =========================================================================
 * Annex-B / RBSP bitstream writer (with 0x00 0x00 0x03 emulation prevention)
 * ========================================================================= */

struct bs_writer {
	uint8_t *buf;
	size_t len;
	size_t cap;
	uint8_t cur_byte;
	int bit_pos; /* 0..7 bits currently placed in cur_byte */
	bool oom;
};

static void bs_init(struct bs_writer *w) {
	memset(w, 0, sizeof(*w));
}

static void bs_free(struct bs_writer *w) {
	free(w->buf);
	memset(w, 0, sizeof(*w));
}

static bool bs_reserve(struct bs_writer *w, size_t extra) {
	if (w->oom) return false;
	if (w->len + extra <= w->cap) return true;
	size_t next = w->cap ? w->cap * 2 : 1024;
	while (next < w->len + extra) next *= 2;
	uint8_t *p = realloc(w->buf, next);
	if (!p) {
		w->oom = true;
		return false;
	}
	w->buf = p;
	w->cap = next;
	return true;
}

static void bs_put_raw_bytes(struct bs_writer *w, const uint8_t *data, size_t n) {
	if (!n || !bs_reserve(w, n)) return;
	memcpy(w->buf + w->len, data, n);
	w->len += n;
}

static void bs_put_bit(struct bs_writer *w, uint32_t bit) {
	w->cur_byte = (uint8_t)((w->cur_byte << 1) | (bit & 1u));
	w->bit_pos++;
	if (w->bit_pos == 8) {
		if (bs_reserve(w, 1)) w->buf[w->len++] = w->cur_byte;
		w->cur_byte = 0;
		w->bit_pos = 0;
	}
}

static void bs_put_bits(struct bs_writer *w, int nbits, uint32_t val) {
	for (int i = nbits - 1; i >= 0; i--)
		bs_put_bit(w, (val >> i) & 1u);
}

static void bs_put_ue(struct bs_writer *w, uint32_t val) {
	uint32_t code = val + 1u;
	int bits = 0;
	for (uint32_t t = code; t > 0; t >>= 1) bits++;
	int zeros = bits - 1;
	for (int i = 0; i < zeros; i++) bs_put_bit(w, 0);
	bs_put_bits(w, bits, code);
}

static void bs_put_se(struct bs_writer *w, int32_t val) {
	uint32_t mapped = val <= 0 ? (uint32_t)(-2 * val) : (uint32_t)(2 * val - 1);
	bs_put_ue(w, mapped);
}

static void bs_put_rbsp_trailing(struct bs_writer *w) {
	bs_put_bit(w, 1);
	while (w->bit_pos != 0) bs_put_bit(w, 0);
}

/* Appends a 4-byte Annex-B start code + NAL header + emulation-prevented RBSP. */
static void bs_emit_nal(struct bs_writer *dst, const uint8_t *nal_hdr, size_t hdr_len,
			const uint8_t *rbsp, size_t rbsp_len) {
	static const uint8_t sc[4] = { 0, 0, 0, 1 };
	bs_put_raw_bytes(dst, sc, 4);
	bs_put_raw_bytes(dst, nal_hdr, hdr_len);
	int zeros = 0;
	for (size_t i = 0; i < rbsp_len; i++) {
		uint8_t b = rbsp[i];
		if (zeros >= 2 && b <= 3) {
			uint8_t epb = 3;
			bs_put_raw_bytes(dst, &epb, 1);
			zeros = 0;
		}
		bs_put_raw_bytes(dst, &b, 1);
		zeros = (b == 0) ? zeros + 1 : 0;
	}
}

/* Appends a slice NAL unit, avoiding duplicate Annex-B start codes if already present. */
static void bs_emit_slice(struct bs_writer *dst, const uint8_t *data, size_t len) {
	if (!data || !len) return;
	bool has_sc = (len >= 4 && data[0] == 0 && data[1] == 0 && data[2] == 0 && data[3] == 1) ||
		      (len >= 3 && data[0] == 0 && data[1] == 0 && data[2] == 1);
	if (!has_sc) {
		static const uint8_t sc[4] = { 0, 0, 0, 1 };
		bs_put_raw_bytes(dst, sc, 4);
	}
	bs_put_raw_bytes(dst, data, len);
}

/* =========================================================================
 * H.264 & HEVC Annex-B parameter-set synthesizers from VA-API buffers
 * ========================================================================= */

static void synth_h264_sps_pps(struct bs_writer *au, VAProfile profile,
			       const VAPictureParameterBufferH264 *p,
			       const VASliceParameterBufferH264 *sl) {
	(void)sl;
	uint8_t profile_idc = 100; /* High */
	uint8_t constraint = 0;
	if (profile == VAProfileH264ConstrainedBaseline) {
		profile_idc = 66;
		constraint = 0xc0; /* constraint_set0_flag | constraint_set1_flag */
	} else if (profile == VAProfileH264Main) {
		profile_idc = 77;
		constraint = 0x40;
	}

	/* --- SPS (NAL type 7) --- */
	struct bs_writer rbsp;
	bs_init(&rbsp);
	bs_put_bits(&rbsp, 8, profile_idc);
	bs_put_bits(&rbsp, 8, constraint);
	bs_put_bits(&rbsp, 8, 51); /* level_idc 5.1 (covers up to 4K60) */
	bs_put_ue(&rbsp, 0);       /* seq_parameter_set_id */
	if (profile_idc == 100 || profile_idc == 110 || profile_idc == 122 || profile_idc == 244) {
		bs_put_ue(&rbsp, p->seq_fields.bits.chroma_format_idc ? p->seq_fields.bits.chroma_format_idc : 1);
		if (p->seq_fields.bits.chroma_format_idc == 3)
			bs_put_bit(&rbsp, p->seq_fields.bits.residual_colour_transform_flag);
		bs_put_ue(&rbsp, p->bit_depth_luma_minus8);
		bs_put_ue(&rbsp, p->bit_depth_chroma_minus8);
		bs_put_bit(&rbsp, 0); /* qpprime_y_zero_transform_bypass_flag */
		bs_put_bit(&rbsp, 0); /* seq_scaling_matrix_present_flag */
	}
	bs_put_ue(&rbsp, p->seq_fields.bits.log2_max_frame_num_minus4);
	bs_put_ue(&rbsp, p->seq_fields.bits.pic_order_cnt_type);
	if (p->seq_fields.bits.pic_order_cnt_type == 0) {
		bs_put_ue(&rbsp, p->seq_fields.bits.log2_max_pic_order_cnt_lsb_minus4);
	} else if (p->seq_fields.bits.pic_order_cnt_type == 1) {
		bs_put_bit(&rbsp, p->seq_fields.bits.delta_pic_order_always_zero_flag);
		bs_put_se(&rbsp, 0);
		bs_put_se(&rbsp, 0);
		bs_put_ue(&rbsp, 0);
	}
	bs_put_ue(&rbsp, p->num_ref_frames ? p->num_ref_frames : 4);
	bs_put_bit(&rbsp, p->seq_fields.bits.gaps_in_frame_num_value_allowed_flag);
	bs_put_ue(&rbsp, p->picture_width_in_mbs_minus1);
	uint32_t pic_h_mbs_minus1 = p->picture_height_in_mbs_minus1;
	uint32_t map_units_minus1 = p->seq_fields.bits.frame_mbs_only_flag
		? pic_h_mbs_minus1
		: ((pic_h_mbs_minus1 + 1u) / 2u > 0 ? (pic_h_mbs_minus1 + 1u) / 2u - 1u : 0u);
	bs_put_ue(&rbsp, map_units_minus1);
	bs_put_bit(&rbsp, p->seq_fields.bits.frame_mbs_only_flag);
	if (!p->seq_fields.bits.frame_mbs_only_flag)
		bs_put_bit(&rbsp, p->seq_fields.bits.mb_adaptive_frame_field_flag);
	bs_put_bit(&rbsp, p->seq_fields.bits.direct_8x8_inference_flag);
	bs_put_bit(&rbsp, 0); /* frame_cropping_flag */
	bs_put_bit(&rbsp, 0); /* vui_parameters_present_flag */
	bs_put_rbsp_trailing(&rbsp);
	uint8_t sps_hdr = 0x67; /* nal_ref_idc=3, type=7 */
	bs_emit_nal(au, &sps_hdr, 1, rbsp.buf, rbsp.len);
	bs_free(&rbsp);

	/* --- PPS (NAL type 8) --- */
	bs_init(&rbsp);
	bs_put_ue(&rbsp, 0); /* pic_parameter_set_id */
	bs_put_ue(&rbsp, 0); /* seq_parameter_set_id */
	bs_put_bit(&rbsp, p->pic_fields.bits.entropy_coding_mode_flag);
	bs_put_bit(&rbsp, p->pic_fields.bits.pic_order_present_flag);
	bs_put_ue(&rbsp, p->num_slice_groups_minus1);
	bs_put_ue(&rbsp, 0); /* num_ref_idx_l0_default_active_minus1 */
	bs_put_ue(&rbsp, 0); /* num_ref_idx_l1_default_active_minus1 */
	bs_put_bit(&rbsp, p->pic_fields.bits.weighted_pred_flag);
	bs_put_bits(&rbsp, 2, p->pic_fields.bits.weighted_bipred_idc);
	bs_put_se(&rbsp, p->pic_init_qp_minus26);
	bs_put_se(&rbsp, p->pic_init_qs_minus26);
	bs_put_se(&rbsp, p->chroma_qp_index_offset);
	bs_put_bit(&rbsp, p->pic_fields.bits.deblocking_filter_control_present_flag);
	bs_put_bit(&rbsp, p->pic_fields.bits.constrained_intra_pred_flag);
	bs_put_bit(&rbsp, p->pic_fields.bits.redundant_pic_cnt_present_flag);
	if (profile_idc == 100 &&
	    (p->pic_fields.bits.transform_8x8_mode_flag ||
	     p->second_chroma_qp_index_offset != p->chroma_qp_index_offset)) {
		bs_put_bit(&rbsp, p->pic_fields.bits.transform_8x8_mode_flag);
		bs_put_bit(&rbsp, 0); /* pic_scaling_matrix_present_flag */
		bs_put_se(&rbsp, p->second_chroma_qp_index_offset);
	}
	bs_put_rbsp_trailing(&rbsp);
	uint8_t pps_hdr = 0x68; /* nal_ref_idc=3, type=8 */
	bs_emit_nal(au, &pps_hdr, 1, rbsp.buf, rbsp.len);
	bs_free(&rbsp);
}

static void synth_hevc_ptl(struct bs_writer *rbsp, uint32_t profile_idc) {
	bs_put_bits(rbsp, 2, 0); /* general_profile_space */
	bs_put_bit(rbsp, 0);     /* general_tier_flag */
	bs_put_bits(rbsp, 5, profile_idc);
	bs_put_bits(rbsp, 32, 1u << (31 - profile_idc)); /* general_profile_compatibility_flag */
	bs_put_bit(rbsp, 1);     /* general_progressive_source_flag */
	bs_put_bit(rbsp, 0);     /* general_interlaced_source_flag */
	bs_put_bit(rbsp, 0);     /* general_non_packed_constraint_flag */
	bs_put_bit(rbsp, 1);     /* general_frame_only_constraint_flag */
	bs_put_bits(rbsp, 32, 0);
	bs_put_bits(rbsp, 12, 0); /* 44 reserved zero bits */
	bs_put_bits(rbsp, 8, 153); /* general_level_idc = Level 5.1 (153 = 5.1 * 30) */
}

static void synth_hevc_vps_sps_pps(struct bs_writer *au, VAProfile profile,
				   const VAPictureParameterBufferHEVC *p) {
	uint32_t profile_idc = (profile == VAProfileHEVCMain10 || p->bit_depth_luma_minus8 > 0) ? 2u : 1u;
	struct bs_writer rbsp;

	/* --- VPS (NAL type 32: hdr 0x40 0x01) --- */
	bs_init(&rbsp);
	bs_put_bits(&rbsp, 4, 0);     /* vps_video_parameter_set_id */
	bs_put_bits(&rbsp, 2, 3);     /* vps_base_layer_internal/available */
	bs_put_bits(&rbsp, 6, 0);     /* vps_max_layers_minus1 */
	bs_put_bits(&rbsp, 3, 0);     /* vps_max_sub_layers_minus1 */
	bs_put_bit(&rbsp, 1);         /* vps_temporal_id_nesting_flag */
	bs_put_bits(&rbsp, 16, 0xffffu);
	synth_hevc_ptl(&rbsp, profile_idc);
	bs_put_bit(&rbsp, 0); /* vps_sub_layer_ordering_info_present_flag */
	bs_put_ue(&rbsp, p->sps_max_dec_pic_buffering_minus1);
	bs_put_ue(&rbsp, p->pic_fields.bits.NoPicReorderingFlag ? 0 : p->sps_max_dec_pic_buffering_minus1);
	bs_put_ue(&rbsp, 0);  /* vps_max_latency_increase_plus1 */
	bs_put_bits(&rbsp, 6, 0);
	bs_put_ue(&rbsp, 0);
	bs_put_bit(&rbsp, 0);
	bs_put_bit(&rbsp, 0);
	bs_put_rbsp_trailing(&rbsp);
	uint8_t vps_hdr[2] = { (uint8_t)(32u << 1), 0x01 };
	bs_emit_nal(au, vps_hdr, 2, rbsp.buf, rbsp.len);
	bs_free(&rbsp);

	/* --- SPS (NAL type 33: hdr 0x42 0x01) --- */
	bs_init(&rbsp);
	bs_put_bits(&rbsp, 4, 0); /* sps_video_parameter_set_id */
	bs_put_bits(&rbsp, 3, 0); /* sps_max_sub_layers_minus1 */
	bs_put_bit(&rbsp, 1);     /* sps_temporal_id_nesting_flag */
	synth_hevc_ptl(&rbsp, profile_idc);
	bs_put_ue(&rbsp, 0);      /* sps_seq_parameter_set_id */
	uint32_t chroma = p->pic_fields.bits.chroma_format_idc ? p->pic_fields.bits.chroma_format_idc : 1u;
	bs_put_ue(&rbsp, chroma);
	if (chroma == 3) bs_put_bit(&rbsp, p->pic_fields.bits.separate_colour_plane_flag);
	bs_put_ue(&rbsp, p->pic_width_in_luma_samples);
	bs_put_ue(&rbsp, p->pic_height_in_luma_samples);
	bs_put_bit(&rbsp, 0); /* conformance_window_flag */
	bs_put_ue(&rbsp, p->bit_depth_luma_minus8);
	bs_put_ue(&rbsp, p->bit_depth_chroma_minus8);
	bs_put_ue(&rbsp, p->log2_max_pic_order_cnt_lsb_minus4);
	bs_put_bit(&rbsp, 0); /* sps_sub_layer_ordering_info_present_flag */
	bs_put_ue(&rbsp, p->sps_max_dec_pic_buffering_minus1);
	bs_put_ue(&rbsp, p->pic_fields.bits.NoPicReorderingFlag ? 0 : p->sps_max_dec_pic_buffering_minus1);
	bs_put_ue(&rbsp, 0);  /* sps_max_latency_increase_plus1 */
	bs_put_ue(&rbsp, p->log2_min_luma_coding_block_size_minus3);
	bs_put_ue(&rbsp, p->log2_diff_max_min_luma_coding_block_size);
	bs_put_ue(&rbsp, p->log2_min_transform_block_size_minus2);
	bs_put_ue(&rbsp, p->log2_diff_max_min_transform_block_size);
	bs_put_ue(&rbsp, p->max_transform_hierarchy_depth_inter);
	bs_put_ue(&rbsp, p->max_transform_hierarchy_depth_intra);
	bs_put_bit(&rbsp, 0); /* scaling_list_enabled_flag */
	bs_put_bit(&rbsp, p->pic_fields.bits.amp_enabled_flag);
	bs_put_bit(&rbsp, p->slice_parsing_fields.bits.sample_adaptive_offset_enabled_flag);
	bs_put_bit(&rbsp, p->pic_fields.bits.pcm_enabled_flag);
	if (p->pic_fields.bits.pcm_enabled_flag) {
		bs_put_bits(&rbsp, 4, p->pcm_sample_bit_depth_luma_minus1);
		bs_put_bits(&rbsp, 4, p->pcm_sample_bit_depth_chroma_minus1);
		bs_put_ue(&rbsp, p->log2_min_pcm_luma_coding_block_size_minus3);
		bs_put_ue(&rbsp, p->log2_diff_max_min_pcm_luma_coding_block_size);
		bs_put_bit(&rbsp, p->pic_fields.bits.pcm_loop_filter_disabled_flag);
	}
	bs_put_ue(&rbsp, 0); /* num_short_term_ref_pic_sets */
	bs_put_bit(&rbsp, p->slice_parsing_fields.bits.long_term_ref_pics_present_flag);
	if (p->slice_parsing_fields.bits.long_term_ref_pics_present_flag)
		bs_put_ue(&rbsp, 0);
	bs_put_bit(&rbsp, p->slice_parsing_fields.bits.sps_temporal_mvp_enabled_flag);
	bs_put_bit(&rbsp, p->pic_fields.bits.strong_intra_smoothing_enabled_flag);
	bs_put_bit(&rbsp, 0); /* vui_parameters_present_flag */
	bs_put_bit(&rbsp, 0); /* sps_extension_present_flag */
	bs_put_rbsp_trailing(&rbsp);
	uint8_t sps_hdr[2] = { (uint8_t)(33u << 1), 0x01 };
	bs_emit_nal(au, sps_hdr, 2, rbsp.buf, rbsp.len);
	bs_free(&rbsp);

	/* --- PPS (NAL type 34: hdr 0x44 0x01) --- */
	bs_init(&rbsp);
	bs_put_ue(&rbsp, 0); /* pps_pic_parameter_set_id */
	bs_put_ue(&rbsp, 0); /* pps_seq_parameter_set_id */
	bs_put_bit(&rbsp, p->slice_parsing_fields.bits.dependent_slice_segments_enabled_flag);
	bs_put_bit(&rbsp, p->slice_parsing_fields.bits.output_flag_present_flag);
	bs_put_bits(&rbsp, 3, p->num_extra_slice_header_bits & 7u);
	bs_put_bit(&rbsp, p->pic_fields.bits.sign_data_hiding_enabled_flag);
	bs_put_bit(&rbsp, p->slice_parsing_fields.bits.cabac_init_present_flag);
	bs_put_ue(&rbsp, p->num_ref_idx_l0_default_active_minus1);
	bs_put_ue(&rbsp, p->num_ref_idx_l1_default_active_minus1);
	bs_put_se(&rbsp, p->init_qp_minus26);
	bs_put_bit(&rbsp, p->pic_fields.bits.constrained_intra_pred_flag);
	bs_put_bit(&rbsp, p->pic_fields.bits.transform_skip_enabled_flag);
	bs_put_bit(&rbsp, p->pic_fields.bits.cu_qp_delta_enabled_flag);
	if (p->pic_fields.bits.cu_qp_delta_enabled_flag)
		bs_put_ue(&rbsp, p->diff_cu_qp_delta_depth);
	bs_put_se(&rbsp, p->pps_cb_qp_offset);
	bs_put_se(&rbsp, p->pps_cr_qp_offset);
	bs_put_bit(&rbsp, p->slice_parsing_fields.bits.pps_slice_chroma_qp_offsets_present_flag);
	bs_put_bit(&rbsp, p->pic_fields.bits.weighted_pred_flag);
	bs_put_bit(&rbsp, p->pic_fields.bits.weighted_bipred_flag);
	bs_put_bit(&rbsp, p->pic_fields.bits.transquant_bypass_enabled_flag);
	bs_put_bit(&rbsp, p->pic_fields.bits.tiles_enabled_flag);
	bs_put_bit(&rbsp, p->pic_fields.bits.entropy_coding_sync_enabled_flag);
	if (p->pic_fields.bits.tiles_enabled_flag) {
		bs_put_ue(&rbsp, p->num_tile_columns_minus1);
		bs_put_ue(&rbsp, p->num_tile_rows_minus1);
		bs_put_bit(&rbsp, 0); /* uniform_spacing_flag */
		for (unsigned i = 0; i <= p->num_tile_columns_minus1 && i < 19; i++)
			bs_put_ue(&rbsp, p->column_width_minus1[i]);
		for (unsigned i = 0; i <= p->num_tile_rows_minus1 && i < 21; i++)
			bs_put_ue(&rbsp, p->row_height_minus1[i]);
		bs_put_bit(&rbsp, p->pic_fields.bits.loop_filter_across_tiles_enabled_flag);
	}
	bs_put_bit(&rbsp, p->pic_fields.bits.pps_loop_filter_across_slices_enabled_flag);
	bs_put_bit(&rbsp, p->slice_parsing_fields.bits.deblocking_filter_override_enabled_flag ||
			  p->slice_parsing_fields.bits.pps_disable_deblocking_filter_flag ||
			  p->pps_beta_offset_div2 != 0 || p->pps_tc_offset_div2 != 0);
	if (p->slice_parsing_fields.bits.deblocking_filter_override_enabled_flag ||
	    p->slice_parsing_fields.bits.pps_disable_deblocking_filter_flag ||
	    p->pps_beta_offset_div2 != 0 || p->pps_tc_offset_div2 != 0) {
		bs_put_bit(&rbsp, p->slice_parsing_fields.bits.deblocking_filter_override_enabled_flag);
		bs_put_bit(&rbsp, p->slice_parsing_fields.bits.pps_disable_deblocking_filter_flag);
		if (!p->slice_parsing_fields.bits.pps_disable_deblocking_filter_flag) {
			bs_put_se(&rbsp, p->pps_beta_offset_div2);
			bs_put_se(&rbsp, p->pps_tc_offset_div2);
		}
	}
	bs_put_bit(&rbsp, 0); /* pps_scaling_list_data_present_flag */
	bs_put_bit(&rbsp, p->slice_parsing_fields.bits.lists_modification_present_flag);
	bs_put_ue(&rbsp, p->log2_parallel_merge_level_minus2);
	bs_put_bit(&rbsp, p->slice_parsing_fields.bits.slice_segment_header_extension_present_flag);
	bs_put_bit(&rbsp, 0); /* pps_extension_present_flag */
	bs_put_rbsp_trailing(&rbsp);
	uint8_t pps_hdr[2] = { (uint8_t)(34u << 1), 0x01 };
	bs_emit_nal(au, pps_hdr, 2, rbsp.buf, rbsp.len);
	bs_free(&rbsp);
}

/* =========================================================================
 * Driver internal state
 * ========================================================================= */

struct kosm_va_config {
	bool used;
	VAProfile profile;
	VAEntrypoint entrypoint;
	uint32_t rt_format;
};

struct kosm_va_surface {
	bool used;
	uint32_t width;
	uint32_t height;
	uint32_t rt_format;
	uint32_t fourcc;
	/* Zero-copy host IOSurface metadata (from 64-byte VDEC_RSP_SURFACE). */
	bool has_host_frame;
	uint32_t host_session_id;
	uint32_t host_surface_handle;
	uint32_t host_iosurface_id;
	uint32_t y_stride;
	uint32_t uv_stride;
	uint64_t frame_id;
	uint64_t pts;
	/* Guest pvg DRM GEM / PRIME handle referencing the host surface. */
	uint32_t gem_handle;
	int dmabuf_fd;
	uint32_t drm_size;
};

struct kosm_va_buffer {
	bool used;
	VABufferType type;
	uint32_t size;
	uint32_t num_elements;
	uint8_t *data;
	size_t alloc_bytes;
	bool mapped;
};

struct kosm_va_image {
	bool used;
	VAImageFormat format;
	uint16_t width;
	uint16_t height;
	VABufferID buf_id;
	VASurfaceID derived_surface;
};

struct kosm_va_context {
	bool used;
	VAConfigID config_id;
	VAProfile profile;
	uint32_t width;
	uint32_t height;
	uint32_t codec;          /* VDEC_CODEC_H264 or VDEC_CODEC_HEVC */
	bool ten_bit;
	uint32_t host_session;   /* session_id on /dev/virtio-ports/com.ruxn.guesthouse.vdec */
	uint32_t host_features;  /* granted VDEC_FEAT_* */
	uint64_t next_pts;
	bool sent_params;
	/* In-progress picture assembly (vaBeginPicture .. vaEndPicture) */
	VASurfaceID cur_target;
	bool has_h264_pic;
	VAPictureParameterBufferH264 h264_pic;
	bool has_h264_slice;
	VASliceParameterBufferH264 h264_slice;
	bool has_hevc_pic;
	VAPictureParameterBufferHEVC hevc_pic;
	bool has_hevc_slice;
	VASliceParameterBufferHEVC hevc_slice;
	uint32_t slice_offsets[KOSM_VA_MAX_SLICES];
	uint32_t slice_sizes[KOSM_VA_MAX_SLICES];
	uint32_t num_slice_params;
	VABufferID slice_data_bufs[KOSM_VA_MAX_SLICES];
	uint32_t num_slice_data;
};

struct kosm_va_driver {
	pthread_mutex_t lock;
	int vdec_fd;
	int drm_fd;
	struct kosm_va_config configs[KOSM_VA_MAX_CONFIGS];
	struct kosm_va_context contexts[KOSM_VA_MAX_CONTEXTS];
	struct kosm_va_surface surfaces[KOSM_VA_MAX_SURFACES];
	struct kosm_va_buffer buffers[KOSM_VA_MAX_BUFFERS];
	struct kosm_va_image images[KOSM_VA_MAX_IMAGES];
};

static struct kosm_va_driver *drv_of(VADriverContextP ctx) {
	return ctx ? (struct kosm_va_driver *)ctx->pDriverData : NULL;
}

static struct kosm_va_config *get_config(struct kosm_va_driver *d, VAConfigID id) {
	if (id < KOSM_VA_CONFIG_BASE || id >= KOSM_VA_CONFIG_BASE + KOSM_VA_MAX_CONFIGS) return NULL;
	struct kosm_va_config *c = &d->configs[id - KOSM_VA_CONFIG_BASE];
	return c->used ? c : NULL;
}

static struct kosm_va_context *get_context(struct kosm_va_driver *d, VAContextID id) {
	if (id < KOSM_VA_CONTEXT_BASE || id >= KOSM_VA_CONTEXT_BASE + KOSM_VA_MAX_CONTEXTS) return NULL;
	struct kosm_va_context *c = &d->contexts[id - KOSM_VA_CONTEXT_BASE];
	return c->used ? c : NULL;
}

static struct kosm_va_surface *get_surface(struct kosm_va_driver *d, VASurfaceID id) {
	if (id < KOSM_VA_SURFACE_BASE || id >= KOSM_VA_SURFACE_BASE + KOSM_VA_MAX_SURFACES) return NULL;
	struct kosm_va_surface *s = &d->surfaces[id - KOSM_VA_SURFACE_BASE];
	return s->used ? s : NULL;
}

static struct kosm_va_buffer *get_buffer(struct kosm_va_driver *d, VABufferID id) {
	if (id < KOSM_VA_BUFFER_BASE || id >= KOSM_VA_BUFFER_BASE + KOSM_VA_MAX_BUFFERS) return NULL;
	struct kosm_va_buffer *b = &d->buffers[id - KOSM_VA_BUFFER_BASE];
	return b->used ? b : NULL;
}

static struct kosm_va_image *get_image(struct kosm_va_driver *d, VAImageID id) {
	if (id < KOSM_VA_IMAGE_BASE || id >= KOSM_VA_IMAGE_BASE + KOSM_VA_MAX_IMAGES) return NULL;
	struct kosm_va_image *im = &d->images[id - KOSM_VA_IMAGE_BASE];
	return im->used ? im : NULL;
}

/* =========================================================================
 * Host vdec.sock transport helpers
 * ========================================================================= */

static bool vdec_ensure_fd(struct kosm_va_driver *d) {
	if (d->vdec_fd >= 0) return true;
	const char *path = getenv(KOSM_VDEC_ENV_DEV);
	d->vdec_fd = kosm_vdec_open_dev(path);
	return d->vdec_fd >= 0;
}

static void vdec_close_fd(struct kosm_va_driver *d) {
	if (d->vdec_fd >= 0) {
		close(d->vdec_fd);
		d->vdec_fd = -1;
	}
}

static bool vdec_session_open(struct kosm_va_driver *d, struct kosm_va_context *c) {
	if (c->host_session != 0 && d->vdec_fd >= 0) return true;
	if (!vdec_ensure_fd(d)) return false;

	uint32_t flags = VDEC_OPEN_IOSURFACE | VDEC_OPEN_RESET;
	if (c->ten_bit) flags |= VDEC_OPEN_10BIT;
	if (!kosm_vdec_send_hdr(d->vdec_fd, VDEC_CMD_OPEN, flags, 0, 1, c->width, c->height, c->codec)) {
		vdec_close_fd(d);
		return false;
	}
	struct vdec_msg_hdr rsp;
	if (!kosm_vdec_read_all(d->vdec_fd, &rsp, sizeof(rsp)) || rsp.magic != VDEC_MAGIC ||
	    rsp.cmd != VDEC_RSP_OK || rsp.session_id == 0) {
		vdec_close_fd(d);
		return false;
	}
	c->host_session = rsp.session_id;
	c->host_features = rsp.extra;
	return true;
}

static void vdec_surface_release_host(struct kosm_va_driver *d, struct kosm_va_surface *s) {
	if (!s->has_host_frame || !s->host_surface_handle) return;
	if (d->vdec_fd >= 0 && s->host_session_id != 0) {
		if (kosm_vdec_send_hdr(d->vdec_fd, VDEC_CMD_FREE_SURFACE, s->host_session_id, 0, 0, 0, 0,
				       s->host_surface_handle)) {
			struct vdec_msg_hdr rsp;
			if (!kosm_vdec_read_all(d->vdec_fd, &rsp, sizeof(rsp)) || rsp.magic != VDEC_MAGIC)
				vdec_close_fd(d);
		} else {
			vdec_close_fd(d);
		}
	}
	s->has_host_frame = false;
	s->host_surface_handle = 0;
	s->host_iosurface_id = 0;
}

static void vdec_surface_release_drm(struct kosm_va_driver *d, struct kosm_va_surface *s) {
	if (s->dmabuf_fd >= 0) {
		close(s->dmabuf_fd);
		s->dmabuf_fd = -1;
	}
#ifndef KOSM_VDEC_USE_STUB_VA
	if (s->gem_handle && d->drm_fd >= 0) {
		struct drm_gem_close gc = { .handle = s->gem_handle };
		(void)ioctl(d->drm_fd, DRM_IOCTL_GEM_CLOSE, &gc);
	}
#else
	(void)d;
#endif
	s->gem_handle = 0;
	s->drm_size = 0;
}

/* Fallback CPU readback via VDEC_CMD_READ_SURFACE, used ONLY if a software consumer
 * calls vaDeriveImage or vaGetImage. Zero bytes cross QEMU in the normal PRIME path. */
static bool vdec_surface_read_cpu(struct kosm_va_driver *d, struct kosm_va_surface *s,
				  uint8_t *dst, size_t dst_cap, size_t *out_len) {
	if (!s->has_host_frame || !s->host_surface_handle || d->vdec_fd < 0) return false;
	if (!kosm_vdec_send_hdr(d->vdec_fd, VDEC_CMD_READ_SURFACE, s->host_session_id, 0, 0, 0, 0,
				s->host_surface_handle)) {
		vdec_close_fd(d);
		return false;
	}
	bool got_frame = false;
	for (;;) {
		struct vdec_msg_hdr rsp;
		if (!kosm_vdec_read_all(d->vdec_fd, &rsp, sizeof(rsp)) || rsp.magic != VDEC_MAGIC) {
			vdec_close_fd(d);
			return false;
		}
		if (rsp.cmd == VDEC_RSP_FRAME) {
			if (rsp.payload_len > dst_cap) {
				/* Drain unread bytes cleanly to keep protocol framed. */
				uint8_t scratch[4096];
				size_t rem = rsp.payload_len;
				while (rem > 0) {
					size_t chunk = rem > sizeof(scratch) ? sizeof(scratch) : rem;
					if (!kosm_vdec_read_all(d->vdec_fd, scratch, chunk)) {
						vdec_close_fd(d);
						return false;
					}
					rem -= chunk;
				}
				return false;
			}
			if (!kosm_vdec_read_all(d->vdec_fd, dst, rsp.payload_len)) {
				vdec_close_fd(d);
				return false;
			}
			if (out_len) *out_len = rsp.payload_len;
			got_frame = true;
		} else if (rsp.cmd == VDEC_RSP_DONE) {
			return got_frame;
		} else {
			return false;
		}
	}
}

/* =========================================================================
 * VA-API VTable implementation
 * ========================================================================= */

static const VAProfile kSupportedProfiles[] = {
	VAProfileH264ConstrainedBaseline,
	VAProfileH264Main,
	VAProfileH264High,
	VAProfileHEVCMain,
	VAProfileHEVCMain10,
};

static bool profile_supported(VAProfile p) {
	for (size_t i = 0; i < sizeof(kSupportedProfiles) / sizeof(kSupportedProfiles[0]); i++) {
		if (kSupportedProfiles[i] == p) return true;
	}
	return false;
}

static VAStatus kosm_QueryConfigProfiles(VADriverContextP ctx, VAProfile *profile_list, int *num_profiles) {
	(void)ctx;
	if (!profile_list || !num_profiles) return VA_STATUS_ERROR_INVALID_PARAMETER;
	int n = (int)(sizeof(kSupportedProfiles) / sizeof(kSupportedProfiles[0]));
	for (int i = 0; i < n; i++) profile_list[i] = kSupportedProfiles[i];
	*num_profiles = n;
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_QueryConfigEntrypoints(VADriverContextP ctx, VAProfile profile,
					    VAEntrypoint *entrypoint_list, int *num_entrypoints) {
	(void)ctx;
	if (!entrypoint_list || !num_entrypoints) return VA_STATUS_ERROR_INVALID_PARAMETER;
	if (!profile_supported(profile)) return VA_STATUS_ERROR_UNSUPPORTED_PROFILE;
	entrypoint_list[0] = VAEntrypointVLD;
	*num_entrypoints = 1;
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_GetConfigAttributes(VADriverContextP ctx, VAProfile profile, VAEntrypoint entrypoint,
					 VAConfigAttrib *attrib_list, int num_attribs) {
	(void)ctx;
	if (!profile_supported(profile)) return VA_STATUS_ERROR_UNSUPPORTED_PROFILE;
	if (entrypoint != VAEntrypointVLD) return VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT;
	for (int i = 0; i < num_attribs; i++) {
		switch (attrib_list[i].type) {
		case VAConfigAttribRTFormat:
			attrib_list[i].value = (profile == VAProfileHEVCMain10)
				? (VA_RT_FORMAT_YUV420 | VA_RT_FORMAT_YUV420_10)
				: VA_RT_FORMAT_YUV420;
			break;
		case VAConfigAttribDecSliceMode:
			attrib_list[i].value = VA_DEC_SLICE_MODE_NORMAL;
			break;
		case VAConfigAttribMaxPictureWidth:
			attrib_list[i].value = VDEC_MAX_SIDE;
			break;
		case VAConfigAttribMaxPictureHeight:
			attrib_list[i].value = VDEC_MAX_SIDE;
			break;
		default:
			attrib_list[i].value = VA_ATTRIB_NOT_SUPPORTED;
			break;
		}
	}
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_CreateConfig(VADriverContextP ctx, VAProfile profile, VAEntrypoint entrypoint,
				  VAConfigAttrib *attrib_list, int num_attribs, VAConfigID *config_id) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !config_id) return VA_STATUS_ERROR_INVALID_PARAMETER;
	if (!profile_supported(profile)) return VA_STATUS_ERROR_UNSUPPORTED_PROFILE;
	if (entrypoint != VAEntrypointVLD) return VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT;

	uint32_t rt_format = (profile == VAProfileHEVCMain10) ? VA_RT_FORMAT_YUV420_10 : VA_RT_FORMAT_YUV420;
	for (int i = 0; i < num_attribs; i++) {
		if (attrib_list[i].type == VAConfigAttribRTFormat) {
			uint32_t v = attrib_list[i].value;
			if ((v & (VA_RT_FORMAT_YUV420 | VA_RT_FORMAT_YUV420_10)) == 0)
				return VA_STATUS_ERROR_UNSUPPORTED_RT_FORMAT;
			rt_format = v;
		}
	}

	pthread_mutex_lock(&d->lock);
	for (int i = 0; i < KOSM_VA_MAX_CONFIGS; i++) {
		if (!d->configs[i].used) {
			d->configs[i].used = true;
			d->configs[i].profile = profile;
			d->configs[i].entrypoint = entrypoint;
			d->configs[i].rt_format = rt_format;
			*config_id = KOSM_VA_CONFIG_BASE + (uint32_t)i;
			pthread_mutex_unlock(&d->lock);
			return VA_STATUS_SUCCESS;
		}
	}
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_ERROR_MAX_NUM_EXCEEDED;
}

static VAStatus kosm_DestroyConfig(VADriverContextP ctx, VAConfigID config_id) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_config *c = get_config(d, config_id);
	if (!c) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_CONFIG;
	}
	memset(c, 0, sizeof(*c));
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_QueryConfigAttributes(VADriverContextP ctx, VAConfigID config_id, VAProfile *profile,
					   VAEntrypoint *entrypoint, VAConfigAttrib *attrib_list,
					   int *num_attribs) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_config *c = get_config(d, config_id);
	if (!c) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_CONFIG;
	}
	if (profile) *profile = c->profile;
	if (entrypoint) *entrypoint = c->entrypoint;
	if (attrib_list && num_attribs) {
		attrib_list[0].type = VAConfigAttribRTFormat;
		attrib_list[0].value = c->rt_format;
		*num_attribs = 1;
	}
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_CreateSurfaces2(VADriverContextP ctx, unsigned int format, unsigned int width,
				     unsigned int height, VASurfaceID *surfaces, unsigned int num_surfaces,
				     VASurfaceAttrib *attrib_list, unsigned int num_attribs) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !surfaces || num_surfaces == 0) return VA_STATUS_ERROR_INVALID_PARAMETER;
	if (width == 0 || height == 0 || width > VDEC_MAX_SIDE || height > VDEC_MAX_SIDE)
		return VA_STATUS_ERROR_RESOLUTION_NOT_SUPPORTED;
	if (format != VA_RT_FORMAT_YUV420 && format != VA_RT_FORMAT_YUV420_10)
		return VA_STATUS_ERROR_UNSUPPORTED_RT_FORMAT;

	uint32_t fourcc = (format == VA_RT_FORMAT_YUV420_10) ? VA_FOURCC_P010 : VA_FOURCC_NV12;
	for (unsigned i = 0; i < num_attribs; i++) {
		if (attrib_list[i].type == VASurfaceAttribPixelFormat) {
			uint32_t pf = (uint32_t)attrib_list[i].value.value.i;
			if (pf == VA_FOURCC_NV12 || pf == VA_FOURCC_P010) fourcc = pf;
		}
	}

	pthread_mutex_lock(&d->lock);
	unsigned allocated = 0;
	for (int i = 0; i < KOSM_VA_MAX_SURFACES && allocated < num_surfaces; i++) {
		if (!d->surfaces[i].used) {
			struct kosm_va_surface *s = &d->surfaces[i];
			memset(s, 0, sizeof(*s));
			s->used = true;
			s->width = width;
			s->height = height;
			s->rt_format = format;
			s->fourcc = fourcc;
			s->y_stride = (fourcc == VA_FOURCC_P010) ? width * 2u : width;
			s->uv_stride = s->y_stride;
			s->dmabuf_fd = -1;
			surfaces[allocated++] = KOSM_VA_SURFACE_BASE + (uint32_t)i;
		}
	}
	if (allocated < num_surfaces) {
		for (unsigned j = 0; j < allocated; j++) {
			struct kosm_va_surface *s = get_surface(d, surfaces[j]);
			if (s) memset(s, 0, sizeof(*s));
		}
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_ALLOCATION_FAILED;
	}
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_CreateSurfaces(VADriverContextP ctx, int width, int height, int format,
				    int num_surfaces, VASurfaceID *surfaces) {
	if (width <= 0 || height <= 0 || num_surfaces <= 0) return VA_STATUS_ERROR_INVALID_PARAMETER;
	return kosm_CreateSurfaces2(ctx, (unsigned int)format, (unsigned int)width, (unsigned int)height,
				    surfaces, (unsigned int)num_surfaces, NULL, 0);
}

static VAStatus kosm_DestroySurfaces(VADriverContextP ctx, VASurfaceID *surface_list, int num_surfaces) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !surface_list || num_surfaces < 0) return VA_STATUS_ERROR_INVALID_PARAMETER;
	pthread_mutex_lock(&d->lock);
	for (int i = 0; i < num_surfaces; i++) {
		struct kosm_va_surface *s = get_surface(d, surface_list[i]);
		if (!s) continue;
		vdec_surface_release_host(d, s);
		vdec_surface_release_drm(d, s);
		memset(s, 0, sizeof(*s));
	}
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_CreateContext(VADriverContextP ctx, VAConfigID config_id, int picture_width,
				   int picture_height, int flag, VASurfaceID *render_targets,
				   int num_render_targets, VAContextID *context) {
	(void)flag;
	(void)render_targets;
	(void)num_render_targets;
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !context || picture_width <= 0 || picture_height <= 0)
		return VA_STATUS_ERROR_INVALID_PARAMETER;

	pthread_mutex_lock(&d->lock);
	struct kosm_va_config *cfg = get_config(d, config_id);
	if (!cfg) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_CONFIG;
	}
	for (int i = 0; i < KOSM_VA_MAX_CONTEXTS; i++) {
		if (!d->contexts[i].used) {
			struct kosm_va_context *c = &d->contexts[i];
			memset(c, 0, sizeof(*c));
			c->used = true;
			c->config_id = config_id;
			c->profile = cfg->profile;
			c->width = (uint32_t)picture_width;
			c->height = (uint32_t)picture_height;
			c->codec = (cfg->profile == VAProfileHEVCMain || cfg->profile == VAProfileHEVCMain10)
				? VDEC_CODEC_HEVC
				: VDEC_CODEC_H264;
			c->ten_bit = (cfg->profile == VAProfileHEVCMain10);
			c->cur_target = VA_INVALID_SURFACE;
			*context = KOSM_VA_CONTEXT_BASE + (uint32_t)i;
			pthread_mutex_unlock(&d->lock);
			return VA_STATUS_SUCCESS;
		}
	}
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_ERROR_MAX_NUM_EXCEEDED;
}

static VAStatus kosm_DestroyContext(VADriverContextP ctx, VAContextID context) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_context *c = get_context(d, context);
	if (!c) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_CONTEXT;
	}
	if (c->host_session != 0 && d->vdec_fd >= 0) {
		if (kosm_vdec_send_hdr(d->vdec_fd, VDEC_CMD_CLOSE, c->host_session, 0, 0, 0, 0, 0)) {
			struct vdec_msg_hdr rsp;
			(void)kosm_vdec_read_all(d->vdec_fd, &rsp, sizeof(rsp));
		}
	}
	memset(c, 0, sizeof(*c));
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_CreateBuffer(VADriverContextP ctx, VAContextID context, VABufferType type,
				  unsigned int size, unsigned int num_elements, void *data,
				  VABufferID *buf_id) {
	(void)context;
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !buf_id || size == 0 || num_elements == 0) return VA_STATUS_ERROR_INVALID_PARAMETER;
	size_t total = (size_t)size * (size_t)num_elements;
	if (total > VDEC_MAX_AU) return VA_STATUS_ERROR_ALLOCATION_FAILED;

	uint8_t *mem = calloc(1, total);
	if (!mem) return VA_STATUS_ERROR_ALLOCATION_FAILED;
	if (data) memcpy(mem, data, total);

	pthread_mutex_lock(&d->lock);
	for (int i = 0; i < KOSM_VA_MAX_BUFFERS; i++) {
		if (!d->buffers[i].used) {
			struct kosm_va_buffer *b = &d->buffers[i];
			b->used = true;
			b->type = type;
			b->size = size;
			b->num_elements = num_elements;
			b->data = mem;
			b->alloc_bytes = total;
			b->mapped = false;
			*buf_id = KOSM_VA_BUFFER_BASE + (uint32_t)i;
			pthread_mutex_unlock(&d->lock);
			return VA_STATUS_SUCCESS;
		}
	}
	pthread_mutex_unlock(&d->lock);
	free(mem);
	return VA_STATUS_ERROR_MAX_NUM_EXCEEDED;
}

static VAStatus kosm_BufferSetNumElements(VADriverContextP ctx, VABufferID buf_id, unsigned int num_elements) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || num_elements == 0) return VA_STATUS_ERROR_INVALID_PARAMETER;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_buffer *b = get_buffer(d, buf_id);
	if (!b) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_BUFFER;
	}
	if ((size_t)b->size * (size_t)num_elements > b->alloc_bytes) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_PARAMETER;
	}
	b->num_elements = num_elements;
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_MapBuffer(VADriverContextP ctx, VABufferID buf_id, void **pbuf) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !pbuf) return VA_STATUS_ERROR_INVALID_PARAMETER;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_buffer *b = get_buffer(d, buf_id);
	if (!b) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_BUFFER;
	}
	b->mapped = true;
	*pbuf = b->data;
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_UnmapBuffer(VADriverContextP ctx, VABufferID buf_id) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_buffer *b = get_buffer(d, buf_id);
	if (!b) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_BUFFER;
	}
	b->mapped = false;
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_DestroyBuffer(VADriverContextP ctx, VABufferID buffer_id) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_buffer *b = get_buffer(d, buffer_id);
	if (!b) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_BUFFER;
	}
	free(b->data);
	memset(b, 0, sizeof(*b));
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_BeginPicture(VADriverContextP ctx, VAContextID context, VASurfaceID render_target) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_context *c = get_context(d, context);
	struct kosm_va_surface *s = get_surface(d, render_target);
	if (!c || !s) {
		pthread_mutex_unlock(&d->lock);
		return !c ? VA_STATUS_ERROR_INVALID_CONTEXT : VA_STATUS_ERROR_INVALID_SURFACE;
	}
	c->cur_target = render_target;
	c->has_h264_pic = false;
	c->has_h264_slice = false;
	c->has_hevc_pic = false;
	c->has_hevc_slice = false;
	c->num_slice_params = 0;
	c->num_slice_data = 0;
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_RenderPicture(VADriverContextP ctx, VAContextID context, VABufferID *buffers,
				   int num_buffers) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !buffers || num_buffers < 0) return VA_STATUS_ERROR_INVALID_PARAMETER;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_context *c = get_context(d, context);
	if (!c) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_CONTEXT;
	}
	for (int i = 0; i < num_buffers; i++) {
		struct kosm_va_buffer *b = get_buffer(d, buffers[i]);
		if (!b) {
			pthread_mutex_unlock(&d->lock);
			return VA_STATUS_ERROR_INVALID_BUFFER;
		}
		switch (b->type) {
		case VAPictureParameterBufferType:
			if (c->codec == VDEC_CODEC_H264 &&
			    b->alloc_bytes >= sizeof(VAPictureParameterBufferH264)) {
				memcpy(&c->h264_pic, b->data, sizeof(c->h264_pic));
				c->has_h264_pic = true;
			} else if (c->codec == VDEC_CODEC_HEVC &&
				   b->alloc_bytes >= sizeof(VAPictureParameterBufferHEVC)) {
				memcpy(&c->hevc_pic, b->data, sizeof(c->hevc_pic));
				c->has_hevc_pic = true;
			}
			break;
		case VASliceParameterBufferType:
			if (c->codec == VDEC_CODEC_H264 &&
			    b->size >= sizeof(VASliceParameterBufferH264)) {
				const VASliceParameterBufferH264 *sp =
					(const VASliceParameterBufferH264 *)b->data;
				c->h264_slice = sp[0];
				c->has_h264_slice = true;
				for (uint32_t k = 0; k < b->num_elements && c->num_slice_params < KOSM_VA_MAX_SLICES;
				     k++) {
					c->slice_offsets[c->num_slice_params] = sp[k].slice_data_offset;
					c->slice_sizes[c->num_slice_params] = sp[k].slice_data_size;
					c->num_slice_params++;
				}
			} else if (c->codec == VDEC_CODEC_HEVC &&
				   b->size >= sizeof(VASliceParameterBufferHEVC)) {
				const VASliceParameterBufferHEVC *sp =
					(const VASliceParameterBufferHEVC *)b->data;
				c->hevc_slice = sp[0];
				c->has_hevc_slice = true;
				for (uint32_t k = 0; k < b->num_elements && c->num_slice_params < KOSM_VA_MAX_SLICES;
				     k++) {
					c->slice_offsets[c->num_slice_params] = sp[k].slice_data_offset;
					c->slice_sizes[c->num_slice_params] = sp[k].slice_data_size;
					c->num_slice_params++;
				}
			}
			break;
		case VASliceDataBufferType:
			if (c->num_slice_data < KOSM_VA_MAX_SLICES)
				c->slice_data_bufs[c->num_slice_data++] = buffers[i];
			break;
		default:
			break;
		}
	}
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_EndPicture(VADriverContextP ctx, VAContextID context) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_context *c = get_context(d, context);
	if (!c) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_CONTEXT;
	}
	struct kosm_va_surface *target = get_surface(d, c->cur_target);
	if (!target) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_SURFACE;
	}

	/* Reconstruct Annex-B access unit from VA-API picture + slice buffers. */
	struct bs_writer au;
	bs_init(&au);
	if (c->codec == VDEC_CODEC_H264 && c->has_h264_pic) {
		if (!c->sent_params || c->h264_pic.frame_num == 0) {
			synth_h264_sps_pps(&au, c->profile, &c->h264_pic,
					   c->has_h264_slice ? &c->h264_slice : NULL);
			c->sent_params = true;
		}
	} else if (c->codec == VDEC_CODEC_HEVC && c->has_hevc_pic) {
		if (!c->sent_params || c->hevc_pic.slice_parsing_fields.bits.IdrPicFlag ||
		    c->hevc_pic.slice_parsing_fields.bits.RapPicFlag) {
			synth_hevc_vps_sps_pps(&au, c->profile, &c->hevc_pic);
			c->sent_params = true;
		}
	}

	for (uint32_t i = 0; i < c->num_slice_data; i++) {
		struct kosm_va_buffer *sb = get_buffer(d, c->slice_data_bufs[i]);
		if (!sb || !sb->data) continue;
		size_t total = (size_t)sb->size * (size_t)sb->num_elements;
		if (i < c->num_slice_params &&
		    (size_t)c->slice_offsets[i] + (size_t)c->slice_sizes[i] <= total &&
		    c->slice_sizes[i] > 0) {
			bs_emit_slice(&au, sb->data + c->slice_offsets[i], c->slice_sizes[i]);
		} else {
			bs_emit_slice(&au, sb->data, total);
		}
	}

	if (au.oom || au.len == 0 || au.len > VDEC_MAX_AU) {
		bs_free(&au);
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_DECODING_ERROR;
	}

	/* Release previous host frame bound to this VA surface before decoding anew. */
	vdec_surface_release_host(d, target);

	if (!vdec_session_open(d, c)) {
		bs_free(&au);
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_OPERATION_FAILED;
	}

	uint64_t pts = c->next_pts++;
	bool ok = kosm_vdec_send_hdr(d->vdec_fd, VDEC_CMD_DECODE, c->host_session,
				     (uint32_t)au.len, pts, 0, 0, 0) &&
		  kosm_vdec_write_all(d->vdec_fd, au.buf, au.len);
	bs_free(&au);
	if (!ok) {
		vdec_close_fd(d);
		c->host_session = 0;
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_DECODING_ERROR;
	}

	/* Receive ONLY the 64-byte vdec_surface_meta reply (0 bytes of raw YUV!). */
	VAStatus st = VA_STATUS_SUCCESS;
	for (;;) {
		struct vdec_msg_hdr rsp;
		if (!kosm_vdec_read_all(d->vdec_fd, &rsp, sizeof(rsp)) || rsp.magic != VDEC_MAGIC) {
			vdec_close_fd(d);
			c->host_session = 0;
			st = VA_STATUS_ERROR_DECODING_ERROR;
			break;
		}
		if (rsp.cmd == VDEC_RSP_SURFACE && rsp.payload_len == sizeof(struct vdec_surface_meta)) {
			struct vdec_surface_meta meta;
			if (!kosm_vdec_read_all(d->vdec_fd, &meta, sizeof(meta))) {
				vdec_close_fd(d);
				c->host_session = 0;
				st = VA_STATUS_ERROR_DECODING_ERROR;
				break;
			}
			target->has_host_frame = (meta.status == 0 && meta.surface_handle != 0);
			target->host_session_id = c->host_session;
			target->host_surface_handle = meta.surface_handle;
			target->host_iosurface_id = meta.iosurface_id;
			target->width = meta.width ? meta.width : target->width;
			target->height = meta.height ? meta.height : target->height;
			target->fourcc = meta.fourcc ? meta.fourcc : target->fourcc;
			target->y_stride = meta.y_stride ? meta.y_stride : target->y_stride;
			target->uv_stride = meta.uv_stride ? meta.uv_stride : target->uv_stride;
			target->frame_id = meta.frame_id;
			target->pts = meta.pts;
		} else if (rsp.cmd == VDEC_RSP_DONE) {
			break;
		} else if (rsp.cmd == VDEC_RSP_ERR) {
			st = (rsp.extra == VDEC_ERR_BACKPRESSURE)
				? VA_STATUS_ERROR_SURFACE_BUSY
				: VA_STATUS_ERROR_DECODING_ERROR;
			break;
		} else {
			/* Unexpected non-zero payload: drain to preserve framing. */
			uint8_t discard[4096];
			size_t rem = rsp.payload_len;
			while (rem > 0) {
				size_t chunk = rem > sizeof(discard) ? sizeof(discard) : rem;
				if (!kosm_vdec_read_all(d->vdec_fd, discard, chunk)) {
					vdec_close_fd(d);
					c->host_session = 0;
					st = VA_STATUS_ERROR_DECODING_ERROR;
					break;
				}
				rem -= chunk;
			}
			if (st != VA_STATUS_SUCCESS) break;
		}
	}

	c->cur_target = VA_INVALID_SURFACE;
	pthread_mutex_unlock(&d->lock);
	return st;
}

static VAStatus kosm_SyncSurface(VADriverContextP ctx, VASurfaceID render_target) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	bool valid = get_surface(d, render_target) != NULL;
	pthread_mutex_unlock(&d->lock);
	return valid ? VA_STATUS_SUCCESS : VA_STATUS_ERROR_INVALID_SURFACE;
}

static VAStatus kosm_QuerySurfaceStatus(VADriverContextP ctx, VASurfaceID render_target,
					VASurfaceStatus *status) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !status) return VA_STATUS_ERROR_INVALID_PARAMETER;
	pthread_mutex_lock(&d->lock);
	bool valid = get_surface(d, render_target) != NULL;
	pthread_mutex_unlock(&d->lock);
	if (!valid) return VA_STATUS_ERROR_INVALID_SURFACE;
	*status = VASurfaceReady;
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_QuerySurfaceError(VADriverContextP ctx, VASurfaceID render_target,
				       VAStatus error_status, void **error_info) {
	(void)ctx;
	(void)render_target;
	(void)error_status;
	if (error_info) *error_info = NULL;
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_PutSurface(VADriverContextP ctx, VASurfaceID surface, void *draw,
				short srcx, short srcy, unsigned short srcw, unsigned short srch,
				short destx, short desty, unsigned short destw, unsigned short desth,
				VARectangle *cliprects, unsigned int number_cliprects, unsigned int flags) {
	(void)ctx; (void)surface; (void)draw; (void)srcx; (void)srcy; (void)srcw; (void)srch;
	(void)destx; (void)desty; (void)destw; (void)desth; (void)cliprects;
	(void)number_cliprects; (void)flags;
	return VA_STATUS_ERROR_UNIMPLEMENTED;
}

static const VAImageFormat kImageFormats[] = {
	{ .fourcc = VA_FOURCC_NV12, .byte_order = VA_LSB_FIRST, .bits_per_pixel = 12, .depth = 8 },
	{ .fourcc = VA_FOURCC_P010, .byte_order = VA_LSB_FIRST, .bits_per_pixel = 24, .depth = 10 },
};

static VAStatus kosm_QueryImageFormats(VADriverContextP ctx, VAImageFormat *format_list, int *num_formats) {
	(void)ctx;
	if (!format_list || !num_formats) return VA_STATUS_ERROR_INVALID_PARAMETER;
	int n = (int)(sizeof(kImageFormats) / sizeof(kImageFormats[0]));
	for (int i = 0; i < n; i++) format_list[i] = kImageFormats[i];
	*num_formats = n;
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_CreateImage(VADriverContextP ctx, VAImageFormat *format, int width, int height,
				 VAImage *image) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !format || !image || width <= 0 || height <= 0)
		return VA_STATUS_ERROR_INVALID_PARAMETER;
	if (format->fourcc != VA_FOURCC_NV12 && format->fourcc != VA_FOURCC_P010)
		return VA_STATUS_ERROR_INVALID_IMAGE_FORMAT;

	uint32_t bpc = (format->fourcc == VA_FOURCC_P010) ? 2u : 1u;
	uint32_t pitch = (uint32_t)width * bpc;
	uint32_t uv_h = ((uint32_t)height + 1u) / 2u;
	uint32_t y_bytes = pitch * (uint32_t)height;
	uint32_t total = y_bytes + pitch * uv_h;

	VABufferID buf_id = VA_INVALID_ID;
	VAStatus st = kosm_CreateBuffer(ctx, 0, VAImageBufferType, total, 1, NULL, &buf_id);
	if (st != VA_STATUS_SUCCESS) return st;

	pthread_mutex_lock(&d->lock);
	for (int i = 0; i < KOSM_VA_MAX_IMAGES; i++) {
		if (!d->images[i].used) {
			struct kosm_va_image *im = &d->images[i];
			im->used = true;
			im->format = *format;
			im->width = (uint16_t)width;
			im->height = (uint16_t)height;
			im->buf_id = buf_id;
			im->derived_surface = VA_INVALID_SURFACE;

			memset(image, 0, sizeof(*image));
			image->image_id = KOSM_VA_IMAGE_BASE + (uint32_t)i;
			image->format = *format;
			image->buf = buf_id;
			image->width = (uint16_t)width;
			image->height = (uint16_t)height;
			image->data_size = total;
			image->num_planes = 2;
			image->pitches[0] = pitch;
			image->pitches[1] = pitch;
			image->offsets[0] = 0;
			image->offsets[1] = y_bytes;
			pthread_mutex_unlock(&d->lock);
			return VA_STATUS_SUCCESS;
		}
	}
	pthread_mutex_unlock(&d->lock);
	kosm_DestroyBuffer(ctx, buf_id);
	return VA_STATUS_ERROR_MAX_NUM_EXCEEDED;
}

static VAStatus kosm_DeriveImage(VADriverContextP ctx, VASurfaceID surface, VAImage *image) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !image) return VA_STATUS_ERROR_INVALID_PARAMETER;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_surface *s = get_surface(d, surface);
	if (!s) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_SURFACE;
	}
	VAImageFormat fmt = (s->fourcc == VA_FOURCC_P010) ? kImageFormats[1] : kImageFormats[0];
	int w = (int)s->width;
	int h = (int)s->height;
	pthread_mutex_unlock(&d->lock);

	VAStatus st = kosm_CreateImage(ctx, &fmt, w, h, image);
	if (st != VA_STATUS_SUCCESS) return st;

	/* On-demand CPU fallback readback from host IOSurface for software consumers. */
	pthread_mutex_lock(&d->lock);
	s = get_surface(d, surface);
	struct kosm_va_image *im = get_image(d, image->image_id);
	struct kosm_va_buffer *buf = get_buffer(d, image->buf);
	if (s && im && buf) {
		im->derived_surface = surface;
		if (s->has_host_frame) {
			size_t got = 0;
			(void)vdec_surface_read_cpu(d, s, buf->data, buf->alloc_bytes, &got);
		}
	}
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_DestroyImage(VADriverContextP ctx, VAImageID image) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_image *im = get_image(d, image);
	if (!im) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_IMAGE;
	}
	VABufferID buf_id = im->buf_id;
	memset(im, 0, sizeof(*im));
	pthread_mutex_unlock(&d->lock);
	if (buf_id != VA_INVALID_ID) (void)kosm_DestroyBuffer(ctx, buf_id);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_SetImagePalette(VADriverContextP ctx, VAImageID image, unsigned char *palette) {
	(void)ctx; (void)image; (void)palette;
	return VA_STATUS_ERROR_UNIMPLEMENTED;
}

static VAStatus kosm_GetImage(VADriverContextP ctx, VASurfaceID surface, int x, int y,
			      unsigned int width, unsigned int height, VAImageID image) {
	(void)x; (void)y; (void)width; (void)height;
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_surface *s = get_surface(d, surface);
	struct kosm_va_image *im = get_image(d, image);
	struct kosm_va_buffer *buf = im ? get_buffer(d, im->buf_id) : NULL;
	if (!s || !im || !buf) {
		pthread_mutex_unlock(&d->lock);
		return !s ? VA_STATUS_ERROR_INVALID_SURFACE : VA_STATUS_ERROR_INVALID_IMAGE;
	}
	bool ok = true;
	if (s->has_host_frame) {
		size_t got = 0;
		ok = vdec_surface_read_cpu(d, s, buf->data, buf->alloc_bytes, &got);
	}
	pthread_mutex_unlock(&d->lock);
	return ok ? VA_STATUS_SUCCESS : VA_STATUS_ERROR_OPERATION_FAILED;
}

static VAStatus kosm_PutImage(VADriverContextP ctx, VASurfaceID surface, VAImageID image,
			      int src_x, int src_y, unsigned int src_width, unsigned int src_height,
			      int dest_x, int dest_y, unsigned int dest_width, unsigned int dest_height) {
	(void)ctx; (void)surface; (void)image; (void)src_x; (void)src_y; (void)src_width;
	(void)src_height; (void)dest_x; (void)dest_y; (void)dest_width; (void)dest_height;
	return VA_STATUS_ERROR_UNIMPLEMENTED;
}

static VAStatus kosm_QuerySubpictureFormats(VADriverContextP ctx, VAImageFormat *format_list,
					    unsigned int *flags, unsigned int *num_formats) {
	(void)ctx; (void)format_list; (void)flags;
	if (num_formats) *num_formats = 0;
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_CreateSubpicture(VADriverContextP ctx, VAImageID image, VASubpictureID *subpicture) {
	(void)ctx; (void)image; (void)subpicture;
	return VA_STATUS_ERROR_UNIMPLEMENTED;
}

static VAStatus kosm_DestroySubpicture(VADriverContextP ctx, VASubpictureID subpicture) {
	(void)ctx; (void)subpicture;
	return VA_STATUS_ERROR_UNIMPLEMENTED;
}

static VAStatus kosm_SetSubpictureImage(VADriverContextP ctx, VASubpictureID subpicture, VAImageID image) {
	(void)ctx; (void)subpicture; (void)image;
	return VA_STATUS_ERROR_UNIMPLEMENTED;
}

static VAStatus kosm_SetSubpictureChromakey(VADriverContextP ctx, VASubpictureID subpicture,
					    unsigned int cmin, unsigned int cmax, unsigned int cmask) {
	(void)ctx; (void)subpicture; (void)cmin; (void)cmax; (void)cmask;
	return VA_STATUS_ERROR_UNIMPLEMENTED;
}

static VAStatus kosm_SetSubpictureGlobalAlpha(VADriverContextP ctx, VASubpictureID subpicture, float alpha) {
	(void)ctx; (void)subpicture; (void)alpha;
	return VA_STATUS_ERROR_UNIMPLEMENTED;
}

static VAStatus kosm_AssociateSubpicture(VADriverContextP ctx, VASubpictureID subpicture,
					 VASurfaceID *target_surfaces, int num_surfaces,
					 short src_x, short src_y, unsigned short src_w, unsigned short src_h,
					 short dst_x, short dst_y, unsigned short dst_w, unsigned short dst_h,
					 unsigned int flags) {
	(void)ctx; (void)subpicture; (void)target_surfaces; (void)num_surfaces;
	(void)src_x; (void)src_y; (void)src_w; (void)src_h;
	(void)dst_x; (void)dst_y; (void)dst_w; (void)dst_h; (void)flags;
	return VA_STATUS_ERROR_UNIMPLEMENTED;
}

static VAStatus kosm_DeassociateSubpicture(VADriverContextP ctx, VASubpictureID subpicture,
					   VASurfaceID *target_surfaces, int num_surfaces) {
	(void)ctx; (void)subpicture; (void)target_surfaces; (void)num_surfaces;
	return VA_STATUS_ERROR_UNIMPLEMENTED;
}

static VAStatus kosm_QueryDisplayAttributes(VADriverContextP ctx, VADisplayAttribute *attr_list,
					    int *num_attributes) {
	(void)ctx; (void)attr_list;
	if (num_attributes) *num_attributes = 0;
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_GetDisplayAttributes(VADriverContextP ctx, VADisplayAttribute *attr_list, int num_attributes) {
	(void)ctx; (void)attr_list; (void)num_attributes;
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_SetDisplayAttributes(VADriverContextP ctx, VADisplayAttribute *attr_list, int num_attributes) {
	(void)ctx; (void)attr_list; (void)num_attributes;
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_QuerySurfaceAttributes(VADriverContextP ctx, VAConfigID config,
					    VASurfaceAttrib *attrib_list, unsigned int *num_attribs) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !num_attribs) return VA_STATUS_ERROR_INVALID_PARAMETER;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_config *cfg = get_config(d, config);
	if (!cfg) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_CONFIG;
	}
	bool is_10bit = (cfg->profile == VAProfileHEVCMain10);
	pthread_mutex_unlock(&d->lock);

	VASurfaceAttrib attrs[7];
	unsigned n = 0;
	attrs[n++] = (VASurfaceAttrib){
		.type = VASurfaceAttribPixelFormat,
		.flags = VA_SURFACE_ATTRIB_GETTABLE | VA_SURFACE_ATTRIB_SETTABLE,
		.value = { .type = VAGenericValueTypeInteger, .value = { .i = (int32_t)VA_FOURCC_NV12 } },
	};
	if (is_10bit) {
		attrs[n++] = (VASurfaceAttrib){
			.type = VASurfaceAttribPixelFormat,
			.flags = VA_SURFACE_ATTRIB_GETTABLE | VA_SURFACE_ATTRIB_SETTABLE,
			.value = { .type = VAGenericValueTypeInteger, .value = { .i = (int32_t)VA_FOURCC_P010 } },
		};
	}
	attrs[n++] = (VASurfaceAttrib){
		.type = VASurfaceAttribMinWidth,
		.flags = VA_SURFACE_ATTRIB_GETTABLE,
		.value = { .type = VAGenericValueTypeInteger, .value = { .i = 16 } },
	};
	attrs[n++] = (VASurfaceAttrib){
		.type = VASurfaceAttribMaxWidth,
		.flags = VA_SURFACE_ATTRIB_GETTABLE,
		.value = { .type = VAGenericValueTypeInteger, .value = { .i = (int32_t)VDEC_MAX_SIDE } },
	};
	attrs[n++] = (VASurfaceAttrib){
		.type = VASurfaceAttribMinHeight,
		.flags = VA_SURFACE_ATTRIB_GETTABLE,
		.value = { .type = VAGenericValueTypeInteger, .value = { .i = 16 } },
	};
	attrs[n++] = (VASurfaceAttrib){
		.type = VASurfaceAttribMaxHeight,
		.flags = VA_SURFACE_ATTRIB_GETTABLE,
		.value = { .type = VAGenericValueTypeInteger, .value = { .i = (int32_t)VDEC_MAX_SIDE } },
	};
	attrs[n++] = (VASurfaceAttrib){
		.type = VASurfaceAttribMemoryType,
		.flags = VA_SURFACE_ATTRIB_GETTABLE | VA_SURFACE_ATTRIB_SETTABLE,
		.value = { .type = VAGenericValueTypeInteger,
			   .value = { .i = (int32_t)(VA_SURFACE_ATTRIB_MEM_TYPE_VA |
						     VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2) } },
	};

	if (!attrib_list) {
		*num_attribs = n;
		return VA_STATUS_SUCCESS;
	}
	unsigned copy = *num_attribs < n ? *num_attribs : n;
	memcpy(attrib_list, attrs, copy * sizeof(attrs[0]));
	*num_attribs = n;
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_BufferInfo(VADriverContextP ctx, VABufferID buf_id, VABufferType *type,
				unsigned int *size, unsigned int *num_elements) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_buffer *b = get_buffer(d, buf_id);
	if (!b) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_BUFFER;
	}
	if (type) *type = b->type;
	if (size) *size = b->size;
	if (num_elements) *num_elements = b->num_elements;
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_AcquireBufferHandle(VADriverContextP ctx, VABufferID buf_id, VABufferInfo *buf_info) {
	(void)ctx; (void)buf_id; (void)buf_info;
	return VA_STATUS_ERROR_UNIMPLEMENTED;
}

static VAStatus kosm_ReleaseBufferHandle(VADriverContextP ctx, VABufferID buf_id) {
	(void)ctx; (void)buf_id;
	return VA_STATUS_ERROR_UNIMPLEMENTED;
}

/* Zero-copy PRIME_2 export: allocates a lightweight pvg GEM/dma-buf handle carrying
 * DRM_FORMAT_MOD_KOSM_VDEC(host_surface_handle) so Vulkan/EGL/Wayland consumers bind
 * directly to the host VideoToolbox IOSurface with zero pixel copies! */
static VAStatus kosm_ExportSurfaceHandle(VADriverContextP ctx, VASurfaceID surface_id,
					 uint32_t mem_type, uint32_t flags, void *descriptor) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !descriptor) return VA_STATUS_ERROR_INVALID_PARAMETER;
	if (mem_type != VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2)
		return VA_STATUS_ERROR_UNSUPPORTED_MEMORY_TYPE;

	pthread_mutex_lock(&d->lock);
	struct kosm_va_surface *s = get_surface(d, surface_id);
	if (!s) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_SURFACE;
	}

	uint32_t y_stride = s->y_stride ? s->y_stride : s->width;
	uint32_t uv_stride = s->uv_stride ? s->uv_stride : y_stride;
	uint32_t y_bytes = y_stride * s->height;
	uint32_t total_size = y_bytes + uv_stride * ((s->height + 1u) / 2u);

	/* On Linux guests with /dev/dri/renderD* (pvg DRM), allocate a lightweight pvg GEM BO
	 * once per VA surface and export its PRIME dma-buf fd. */
#ifndef KOSM_VDEC_USE_STUB_VA
	if (s->dmabuf_fd < 0 && d->drm_fd >= 0) {
		/* Minimal 16x16 proxy surface BO: actual YUV pixels remain zero-copy on the host
		 * IOSurface referenced by DRM_FORMAT_MOD_KOSM_VDEC(host_surface_handle). */
		struct drm_pvg_bo_create bo = {
			.flags = PVG_BO_SURFACE,
			.width = 16,
			.height = 16,
		};
		if (ioctl(d->drm_fd, DRM_IOCTL_PVG_BO_CREATE, &bo) == 0) {
			struct drm_prime_handle prime = {
				.handle = bo.handle,
				.flags = DRM_CLOEXEC,
				.fd = -1,
			};
			if (ioctl(d->drm_fd, DRM_IOCTL_PRIME_HANDLE_TO_FD, &prime) == 0 && prime.fd >= 0) {
				s->gem_handle = bo.handle;
				s->dmabuf_fd = prime.fd;
				s->drm_size = (uint32_t)bo.size;
			} else {
				struct drm_gem_close gc = { .handle = bo.handle };
				(void)ioctl(d->drm_fd, DRM_IOCTL_GEM_CLOSE, &gc);
			}
		}
	}
#endif

	int export_fd = -1;
	if (s->dmabuf_fd >= 0) {
		export_fd = dup(s->dmabuf_fd);
	} else {
		/* Headless/test fallback when no DRM node is attached. */
		export_fd = open("/dev/null", O_RDONLY | O_CLOEXEC);
	}
	if (export_fd < 0) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_ALLOCATION_FAILED;
	}

	VADRMPRIMESurfaceDescriptor *desc = (VADRMPRIMESurfaceDescriptor *)descriptor;
	memset(desc, 0, sizeof(*desc));
	bool is_p010 = (s->fourcc == VA_FOURCC_P010);
	desc->fourcc = is_p010 ? DRM_FORMAT_P010 : DRM_FORMAT_NV12;
	desc->width = s->width;
	desc->height = s->height;
	desc->num_objects = 1;
	desc->objects[0].fd = export_fd;
	desc->objects[0].size = s->drm_size ? s->drm_size : total_size;
	desc->objects[0].drm_format_modifier = s->has_host_frame
		? DRM_FORMAT_MOD_KOSM_VDEC(s->host_surface_handle)
		: DRM_FORMAT_MOD_LINEAR;

	if (flags & VA_EXPORT_SURFACE_COMPOSED_LAYERS) {
		desc->num_layers = 1;
		desc->layers[0].drm_format = desc->fourcc;
		desc->layers[0].num_planes = 2;
		desc->layers[0].object_index[0] = 0;
		desc->layers[0].offset[0] = 0;
		desc->layers[0].pitch[0] = y_stride;
		desc->layers[0].object_index[1] = 0;
		desc->layers[0].offset[1] = y_bytes;
		desc->layers[0].pitch[1] = uv_stride;
	} else {
		/* Default: VA_EXPORT_SURFACE_SEPARATE_LAYERS */
		desc->num_layers = 2;
		desc->layers[0].drm_format = is_p010 ? DRM_FORMAT_R16 : DRM_FORMAT_R8;
		desc->layers[0].num_planes = 1;
		desc->layers[0].object_index[0] = 0;
		desc->layers[0].offset[0] = 0;
		desc->layers[0].pitch[0] = y_stride;

		desc->layers[1].drm_format = is_p010 ? DRM_FORMAT_GR1616 : DRM_FORMAT_GR88;
		desc->layers[1].num_planes = 1;
		desc->layers[1].object_index[0] = 0;
		desc->layers[1].offset[0] = y_bytes;
		desc->layers[1].pitch[0] = uv_stride;
	}

	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_Terminate(VADriverContextP ctx) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_SUCCESS;

	pthread_mutex_lock(&d->lock);
	for (int i = 0; i < KOSM_VA_MAX_SURFACES; i++) {
		if (d->surfaces[i].used) {
			vdec_surface_release_host(d, &d->surfaces[i]);
			vdec_surface_release_drm(d, &d->surfaces[i]);
		}
	}
	for (int i = 0; i < KOSM_VA_MAX_CONTEXTS; i++) {
		if (d->contexts[i].used && d->contexts[i].host_session && d->vdec_fd >= 0) {
			if (kosm_vdec_send_hdr(d->vdec_fd, VDEC_CMD_CLOSE, d->contexts[i].host_session, 0, 0, 0, 0, 0)) {
				struct vdec_msg_hdr rsp;
				(void)kosm_vdec_read_all(d->vdec_fd, &rsp, sizeof(rsp));
			}
		}
	}
	for (int i = 0; i < KOSM_VA_MAX_BUFFERS; i++) {
		if (d->buffers[i].used) free(d->buffers[i].data);
	}
	vdec_close_fd(d);
	pthread_mutex_unlock(&d->lock);
	pthread_mutex_destroy(&d->lock);
	free(d);
	ctx->pDriverData = NULL;
	return VA_STATUS_SUCCESS;
}

/* =========================================================================
 * Driver entry point (exported for libva loader)
 * ========================================================================= */

static VAStatus kosm_driver_init(VADriverContextP ctx) {
	if (!ctx || !ctx->vtable) return VA_STATUS_ERROR_INVALID_DISPLAY;

	struct kosm_va_driver *d = calloc(1, sizeof(*d));
	if (!d) return VA_STATUS_ERROR_ALLOCATION_FAILED;
	pthread_mutex_init(&d->lock, NULL);
	d->vdec_fd = -1;
	d->drm_fd = -1;
	if (ctx->drm_state) {
		const struct drm_state *ds = (const struct drm_state *)ctx->drm_state;
		d->drm_fd = ds->fd;
	}

	ctx->version_major = VA_MAJOR_VERSION;
	ctx->version_minor = VA_MINOR_VERSION;
	ctx->max_profiles = (int)(sizeof(kSupportedProfiles) / sizeof(kSupportedProfiles[0]));
	ctx->max_entrypoints = 1;
	ctx->max_attributes = 4;
	ctx->max_image_formats = (int)(sizeof(kImageFormats) / sizeof(kImageFormats[0]));
	ctx->max_subpic_formats = 0;
	ctx->max_display_attributes = 0;
	ctx->str_vendor = KOSM_VA_VENDOR;
	ctx->pDriverData = d;

	struct VADriverVTable *v = ctx->vtable;
	v->vaTerminate = kosm_Terminate;
	v->vaQueryConfigProfiles = kosm_QueryConfigProfiles;
	v->vaQueryConfigEntrypoints = kosm_QueryConfigEntrypoints;
	v->vaGetConfigAttributes = kosm_GetConfigAttributes;
	v->vaCreateConfig = kosm_CreateConfig;
	v->vaDestroyConfig = kosm_DestroyConfig;
	v->vaQueryConfigAttributes = kosm_QueryConfigAttributes;
	v->vaCreateSurfaces = kosm_CreateSurfaces;
	v->vaCreateSurfaces2 = kosm_CreateSurfaces2;
	v->vaDestroySurfaces = kosm_DestroySurfaces;
	v->vaCreateContext = kosm_CreateContext;
	v->vaDestroyContext = kosm_DestroyContext;
	v->vaCreateBuffer = kosm_CreateBuffer;
	v->vaBufferSetNumElements = kosm_BufferSetNumElements;
	v->vaMapBuffer = kosm_MapBuffer;
	v->vaUnmapBuffer = kosm_UnmapBuffer;
	v->vaDestroyBuffer = kosm_DestroyBuffer;
	v->vaBeginPicture = kosm_BeginPicture;
	v->vaRenderPicture = kosm_RenderPicture;
	v->vaEndPicture = kosm_EndPicture;
	v->vaSyncSurface = kosm_SyncSurface;
	v->vaQuerySurfaceStatus = kosm_QuerySurfaceStatus;
	v->vaQuerySurfaceError = kosm_QuerySurfaceError;
	v->vaPutSurface = kosm_PutSurface;
	v->vaQueryImageFormats = kosm_QueryImageFormats;
	v->vaCreateImage = kosm_CreateImage;
	v->vaDeriveImage = kosm_DeriveImage;
	v->vaDestroyImage = kosm_DestroyImage;
	v->vaSetImagePalette = kosm_SetImagePalette;
	v->vaGetImage = kosm_GetImage;
	v->vaPutImage = kosm_PutImage;
	v->vaQuerySubpictureFormats = kosm_QuerySubpictureFormats;
	v->vaCreateSubpicture = kosm_CreateSubpicture;
	v->vaDestroySubpicture = kosm_DestroySubpicture;
	v->vaSetSubpictureImage = kosm_SetSubpictureImage;
	v->vaSetSubpictureChromakey = kosm_SetSubpictureChromakey;
	v->vaSetSubpictureGlobalAlpha = kosm_SetSubpictureGlobalAlpha;
	v->vaAssociateSubpicture = kosm_AssociateSubpicture;
	v->vaDeassociateSubpicture = kosm_DeassociateSubpicture;
	v->vaQueryDisplayAttributes = kosm_QueryDisplayAttributes;
	v->vaGetDisplayAttributes = kosm_GetDisplayAttributes;
	v->vaSetDisplayAttributes = kosm_SetDisplayAttributes;
	v->vaQuerySurfaceAttributes = kosm_QuerySurfaceAttributes;
	v->vaBufferInfo = kosm_BufferInfo;
	v->vaAcquireBufferHandle = kosm_AcquireBufferHandle;
	v->vaReleaseBufferHandle = kosm_ReleaseBufferHandle;
	v->vaExportSurfaceHandle = kosm_ExportSurfaceHandle;
	return VA_STATUS_SUCCESS;
}

#define KOSM_PASTE2(a, b)    a##b
#define KOSM_PASTE(a, b)     KOSM_PASTE2(a, b)
#define KOSM_VA_INIT_SYM     KOSM_PASTE(KOSM_PASTE(KOSM_PASTE(__vaDriverInit_, VA_MAJOR_VERSION), _), VA_MINOR_VERSION)

__attribute__((visibility("default"))) VAStatus KOSM_VA_INIT_SYM(VADriverContextP ctx) {
	return kosm_driver_init(ctx);
}

#if VA_MINOR_VERSION != 0
__attribute__((visibility("default"))) VAStatus __vaDriverInit_1_0(VADriverContextP ctx) {
	return kosm_driver_init(ctx);
}
#endif
