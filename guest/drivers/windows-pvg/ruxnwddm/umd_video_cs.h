// SPDX-License-Identifier: MIT
//
// Format support, YCbCr-to-RGB matrices (NV12 8-bit and P010 10-bit), and
// colour-space conversion answers for umd_video.c. Kept self-contained so
// host tests can check every colour-space combination without a Windows kit.

#ifndef RUXNWDDM_UMD_VIDEO_CS_H
#define RUXNWDDM_UMD_VIDEO_CS_H

enum vp_matrix {
	VP_MATRIX_BT601 = 0,
	VP_MATRIX_BT709 = 1,
	VP_MATRIX_BT2020 = 2,
};

static inline BOOL vp_is_yuv_format(DXGI_FORMAT fmt)
{
	return fmt == DXGI_FORMAT_NV12 || fmt == DXGI_FORMAT_P010;
}

static inline BOOL vp_is_srgb_format(DXGI_FORMAT fmt)
{
	return fmt == DXGI_FORMAT_B8G8R8A8_UNORM_SRGB || fmt == DXGI_FORMAT_R8G8B8A8_UNORM_SRGB;
}

static inline BOOL vp_input_format_ok(DXGI_FORMAT fmt)
{
	switch (fmt) {
	case DXGI_FORMAT_NV12:
	case DXGI_FORMAT_P010:
	case DXGI_FORMAT_B8G8R8A8_UNORM:
	case DXGI_FORMAT_B8G8R8X8_UNORM:
	case DXGI_FORMAT_B8G8R8A8_UNORM_SRGB:
	case DXGI_FORMAT_R8G8B8A8_UNORM:
	case DXGI_FORMAT_R8G8B8A8_UNORM_SRGB:
	case DXGI_FORMAT_R10G10B10A2_UNORM:
	case DXGI_FORMAT_R16G16B16A16_FLOAT:
		return TRUE;
	default:
		return FALSE;
	}
}

static inline BOOL vp_output_format_ok(DXGI_FORMAT fmt)
{
	switch (fmt) {
	case DXGI_FORMAT_B8G8R8A8_UNORM:
	case DXGI_FORMAT_B8G8R8X8_UNORM:
	case DXGI_FORMAT_B8G8R8A8_UNORM_SRGB:
	case DXGI_FORMAT_R8G8B8A8_UNORM:
	case DXGI_FORMAT_R8G8B8A8_UNORM_SRGB:
	case DXGI_FORMAT_R10G10B10A2_UNORM:
	case DXGI_FORMAT_R16G16B16A16_FLOAT:
		return TRUE;
	default:
		return FALSE;
	}
}

static inline BOOL vp_is_full_rgb_space(D3DDDI_COLOR_SPACE_TYPE cs)
{
	switch (cs) {
	case D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P709:
	case D3DDDI_COLOR_SPACE_RGB_FULL_G10_NONE_P709:
	case D3DDDI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020:
	case D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020:
	case D3DDDI_COLOR_SPACE_RGB_FULL_G10_NONE_P2020:
		return TRUE;
	default:
		return FALSE;
	}
}

// Compute dot(float4(y, u, v, 1), row) for normalized UNORM plane samples.
// NV12 stores 8-bit codes in R8_UNORM/R8G8_UNORM; P010 stores 10-bit codes
// in the upper 10 bits of R16_UNORM/R16G16_UNORM (code * 64 / 65535).
static inline void vp_ycbcr_matrix(enum vp_matrix mat, BOOL full, BOOL p010,
				   FLOAT r_row[4], FLOAT g_row[4], FLOAT b_row[4])
{
	double kr, kb, kg, c_r, c_gb, c_gr, c_b;
	double y_scale, y_zero, c_scale, c_mid;

	if (mat == VP_MATRIX_BT2020) {
		kr = 0.2627;
		kb = 0.0593;
	} else if (mat == VP_MATRIX_BT709) {
		kr = 0.2126;
		kb = 0.0722;
	} else {
		kr = 0.2990;
		kb = 0.1140;
	}
	kg = 1.0 - kr - kb;
	c_r = 2.0 * (1.0 - kr);
	c_gb = -2.0 * kb * (1.0 - kb) / kg;
	c_gr = -2.0 * kr * (1.0 - kr) / kg;
	c_b = 2.0 * (1.0 - kb);

	if (p010) {
		// 10-bit codes shifted left by 6 into 16-bit UNORM:
		// studio Y [64, 940] -> [4096, 60160], C [64, 960] -> [4096, 61440];
		// full [0, 1023] -> [0, 65472], chroma zero 512 -> 32768.
		c_mid = 32768.0 / 65535.0;
		if (full) {
			y_scale = 65535.0 / 65472.0;
			y_zero = 0.0;
			c_scale = 65535.0 / 65472.0;
		} else {
			y_scale = 65535.0 / 56064.0;
			y_zero = 4096.0 / 65535.0;
			c_scale = 65535.0 / 57344.0;
		}
	} else {
		c_mid = 128.0 / 255.0;
		if (full) {
			y_scale = 1.0;
			y_zero = 0.0;
			c_scale = 1.0;
		} else {
			y_scale = 255.0 / 219.0;
			y_zero = 16.0 / 255.0;
			c_scale = 255.0 / 224.0;
		}
	}

	r_row[0] = (FLOAT)y_scale;
	r_row[1] = 0.0f;
	r_row[2] = (FLOAT)(c_r * c_scale);
	r_row[3] = (FLOAT)(-(y_scale * y_zero + c_r * c_scale * c_mid));

	g_row[0] = (FLOAT)y_scale;
	g_row[1] = (FLOAT)(c_gb * c_scale);
	g_row[2] = (FLOAT)(c_gr * c_scale);
	g_row[3] = (FLOAT)(-(y_scale * y_zero + (c_gb + c_gr) * c_scale * c_mid));

	b_row[0] = (FLOAT)y_scale;
	b_row[1] = (FLOAT)(c_b * c_scale);
	b_row[2] = 0.0f;
	b_row[3] = (FLOAT)(-(y_scale * y_zero + c_b * c_scale * c_mid));
}

static inline BOOL vp_stream_color_space1(D3DDDI_COLOR_SPACE_TYPE cs, enum vp_matrix *mat, BOOL *full)
{
	switch (cs) {
	case D3DDDI_COLOR_SPACE_YCBCR_FULL_G22_NONE_P709_X601:
	case D3DDDI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601:
		*mat = VP_MATRIX_BT601;
		*full = TRUE;
		return TRUE;
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601:
		*mat = VP_MATRIX_BT601;
		*full = FALSE;
		return TRUE;
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709:
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G24_LEFT_P709:
		*mat = VP_MATRIX_BT709;
		*full = FALSE;
		return TRUE;
	case D3DDDI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709:
		*mat = VP_MATRIX_BT709;
		*full = TRUE;
		return TRUE;
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P2020:
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_TOPLEFT_P2020:
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020:
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G2084_TOPLEFT_P2020:
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_GHLG_TOPLEFT_P2020:
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G24_LEFT_P2020:
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G24_TOPLEFT_P2020:
		*mat = VP_MATRIX_BT2020;
		*full = FALSE;
		return TRUE;
	case D3DDDI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P2020:
	case D3DDDI_COLOR_SPACE_YCBCR_FULL_GHLG_TOPLEFT_P2020:
		*mat = VP_MATRIX_BT2020;
		*full = TRUE;
		return TRUE;
	default:
		return FALSE;
	}
}

// Honest capability check: only matrix + nominal-range YCbCr->RGB without
// gamut conversion, transfer conversion, or tone mapping; and same-space
// full-range RGB scaling. HLG and PQ->SDR/linear are unsupported.
static inline BOOL vp_conversion_supported(DXGI_FORMAT in_fmt, D3DDDI_COLOR_SPACE_TYPE in_cs,
					   DXGI_FORMAT out_fmt, D3DDDI_COLOR_SPACE_TYPE out_cs)
{
	if (!vp_input_format_ok(in_fmt) || !vp_output_format_ok(out_fmt))
		return FALSE;
	if (!vp_is_yuv_format(in_fmt)) {
		// An sRGB view on one side only would convert the values.
		if (in_cs != out_cs || !vp_is_full_rgb_space(in_cs) ||
		    vp_is_srgb_format(in_fmt) != vp_is_srgb_format(out_fmt))
			return FALSE;
		if ((in_cs == D3DDDI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 ||
		     in_cs == D3DDDI_COLOR_SPACE_RGB_FULL_G10_NONE_P709 ||
		     in_cs == D3DDDI_COLOR_SPACE_RGB_FULL_G10_NONE_P2020) &&
		    (vp_is_srgb_format(in_fmt) || vp_is_srgb_format(out_fmt)))
			return FALSE;
		return TRUE;
	}
	if (vp_is_srgb_format(out_fmt))
		return FALSE;
	switch (in_cs) {
	case D3DDDI_COLOR_SPACE_YCBCR_FULL_G22_NONE_P709_X601:
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601:
	case D3DDDI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601:
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709:
	case D3DDDI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709:
		return out_cs == D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P2020:
	case D3DDDI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P2020:
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_TOPLEFT_P2020:
		return out_cs == D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020;
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020:
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G2084_TOPLEFT_P2020:
		// Non-constant-luminance PQ YCbCr -> PQ RGB uses the BT.2020
		// matrix directly without EOTF or tone mapping.
		return out_cs == D3DDDI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
	case D3DDDI_COLOR_SPACE_YCBCR_STUDIO_GHLG_TOPLEFT_P2020:
	case D3DDDI_COLOR_SPACE_YCBCR_FULL_GHLG_TOPLEFT_P2020:
	default:
		return FALSE;
	}
}

#endif
