// SPDX-License-Identifier: MIT
// Unit tests for VideoProcessor P010/NV12 YCbCr matrices and D3D11 color space
// conversion capability checks (umd_video_cs.h).

#include <assert.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>

typedef int BOOL;
typedef float FLOAT;
#define TRUE 1
#define FALSE 0

typedef enum {
	DXGI_FORMAT_UNKNOWN = 0,
	DXGI_FORMAT_R16G16B16A16_FLOAT = 10,
	DXGI_FORMAT_R10G10B10A2_UNORM = 24,
	DXGI_FORMAT_R8G8B8A8_UNORM = 28,
	DXGI_FORMAT_R8G8B8A8_UNORM_SRGB = 29,
	DXGI_FORMAT_B8G8R8A8_UNORM = 87,
	DXGI_FORMAT_B8G8R8X8_UNORM = 88,
	DXGI_FORMAT_B8G8R8A8_UNORM_SRGB = 91,
	DXGI_FORMAT_NV12 = 103,
	DXGI_FORMAT_P010 = 104,
	DXGI_FORMAT_P016 = 105,
	DXGI_FORMAT_YUY2 = 107,
} DXGI_FORMAT;

typedef enum {
	D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P709 = 0,
	D3DDDI_COLOR_SPACE_RGB_FULL_G10_NONE_P709 = 1,
	D3DDDI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P709 = 2,
	D3DDDI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P2020 = 3,
	D3DDDI_COLOR_SPACE_RESERVED = 4,
	D3DDDI_COLOR_SPACE_YCBCR_FULL_G22_NONE_P709_X601 = 5,
	D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601 = 6,
	D3DDDI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601 = 7,
	D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709 = 8,
	D3DDDI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709 = 9,
	D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P2020 = 10,
	D3DDDI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P2020 = 11,
	D3DDDI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 = 12,
	D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020 = 13,
	D3DDDI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020 = 14,
	D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_TOPLEFT_P2020 = 15,
	D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G2084_TOPLEFT_P2020 = 16,
	D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020 = 17,
	D3DDDI_COLOR_SPACE_YCBCR_STUDIO_GHLG_TOPLEFT_P2020 = 18,
	D3DDDI_COLOR_SPACE_YCBCR_FULL_GHLG_TOPLEFT_P2020 = 19,
	D3DDDI_COLOR_SPACE_RGB_STUDIO_G24_NONE_P709 = 20,
	D3DDDI_COLOR_SPACE_RGB_STUDIO_G24_NONE_P2020 = 21,
	D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G24_LEFT_P709 = 22,
	D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G24_LEFT_P2020 = 23,
	D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G24_TOPLEFT_P2020 = 24,
	D3DDDI_COLOR_SPACE_RGB_FULL_G10_NONE_P2020 = 25,
	D3DDDI_COLOR_SPACE_CUSTOM = 0xFFFFFFFF,
} D3DDDI_COLOR_SPACE_TYPE;

#include "../../guest/drivers/windows-pvg/ruxnwddm/umd_video_cs.h"

static float sat(float v) { return v < 0.0f ? 0.0f : v > 1.0f ? 1.0f : v; }

static void eval_rgb(enum vp_matrix mat, BOOL full, BOOL p010,
		     double r_in, double g_in, double b_in, float out[3])
{
	double kr = mat == VP_MATRIX_BT2020 ? 0.2627 : mat == VP_MATRIX_BT709 ? 0.2126 : 0.2990;
	double kb = mat == VP_MATRIX_BT2020 ? 0.0593 : mat == VP_MATRIX_BT709 ? 0.0722 : 0.1140;
	double kg = 1.0 - kr - kb;
	double y = kr * r_in + kg * g_in + kb * b_in;
	double cb = (b_in - y) / (2.0 * (1.0 - kb));
	double cr = (r_in - y) / (2.0 * (1.0 - kr));
	float ys, us, vs;
	if (p010) {
		int y10 = (int)llround(full ? y * 1023.0 : 64.0 + y * 876.0);
		int u10 = (int)llround(full ? 512.0 + cb * 1023.0 : 512.0 + cb * 896.0);
		int v10 = (int)llround(full ? 512.0 + cr * 1023.0 : 512.0 + cr * 896.0);
		if (y10 < 0) y10 = 0; else if (y10 > 1023) y10 = 1023;
		if (u10 < 0) u10 = 0; else if (u10 > 1023) u10 = 1023;
		if (v10 < 0) v10 = 0; else if (v10 > 1023) v10 = 1023;
		ys = (float)((uint16_t)(y10 << 6)) / 65535.0f;
		us = (float)((uint16_t)(u10 << 6)) / 65535.0f;
		vs = (float)((uint16_t)(v10 << 6)) / 65535.0f;
	} else {
		int y8 = (int)llround(full ? y * 255.0 : 16.0 + y * 219.0);
		int u8 = (int)llround(full ? 128.0 + cb * 255.0 : 128.0 + cb * 224.0);
		int v8 = (int)llround(full ? 128.0 + cr * 255.0 : 128.0 + cr * 224.0);
		if (y8 < 0) y8 = 0; else if (y8 > 255) y8 = 255;
		if (u8 < 0) u8 = 0; else if (u8 > 255) u8 = 255;
		if (v8 < 0) v8 = 0; else if (v8 > 255) v8 = 255;
		ys = (float)y8 / 255.0f;
		us = (float)u8 / 255.0f;
		vs = (float)v8 / 255.0f;
	}
	FLOAT r[4], g[4], b[4];
	vp_ycbcr_matrix(mat, full, p010, r, g, b);
	out[0] = sat(r[0] * ys + r[1] * us + r[2] * vs + r[3]);
	out[1] = sat(g[0] * ys + g[1] * us + g[2] * vs + g[3]);
	out[2] = sat(b[0] * ys + b[1] * us + b[2] * vs + b[3]);
}

static void test_matrices(void)
{
	const double bars[][3] = {
		{0, 0, 0}, {1, 1, 1}, {1, 0, 0}, {0, 1, 0}, {0, 0, 1}, {0.5, 0.25, 0.75},
	};
	for (int p010 = 0; p010 < 2; ++p010) {
		float tol = p010 ? 0.003f : 0.01f;
		for (int full = 0; full < 2; ++full) {
			for (int mat = VP_MATRIX_BT601; mat <= VP_MATRIX_BT2020; ++mat) {
				for (size_t i = 0; i < sizeof(bars) / sizeof(bars[0]); ++i) {
					float rgb[3];
					eval_rgb((enum vp_matrix)mat, full, p010, bars[i][0], bars[i][1], bars[i][2], rgb);
					assert(fabsf(rgb[0] - (float)bars[i][0]) < tol);
					assert(fabsf(rgb[1] - (float)bars[i][1]) < tol);
					assert(fabsf(rgb[2] - (float)bars[i][2]) < tol);
				}
			}
		}
	}
	// Verify P010 limited white (940<<6 = 60160) hits 1.000 and full white (1023<<6 = 65472) hits 1.000.
	FLOAT r[4], g[4], b[4];
	vp_ycbcr_matrix(VP_MATRIX_BT2020, FALSE, TRUE, r, g, b);
	float y_lim_w = 60160.0f / 65535.0f, c_mid = 32768.0f / 65535.0f;
	assert(fabsf(r[0] * y_lim_w + r[2] * c_mid + r[3] - 1.0f) < 1e-5f);
	vp_ycbcr_matrix(VP_MATRIX_BT2020, TRUE, TRUE, r, g, b);
	float y_full_w = 65472.0f / 65535.0f;
	assert(fabsf(r[0] * y_full_w + r[2] * c_mid + r[3] - 1.0f) < 1e-5f);
}

static void test_stream_cs1(void)
{
	enum vp_matrix mat;
	BOOL full;
	assert(vp_stream_color_space1(D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601, &mat, &full));
	assert(mat == VP_MATRIX_BT601 && !full);
	assert(vp_stream_color_space1(D3DDDI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601, &mat, &full));
	assert(mat == VP_MATRIX_BT601 && full);
	assert(vp_stream_color_space1(D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, &mat, &full));
	assert(mat == VP_MATRIX_BT709 && !full);
	assert(vp_stream_color_space1(D3DDDI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709, &mat, &full));
	assert(mat == VP_MATRIX_BT709 && full);
	assert(vp_stream_color_space1(D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020, &mat, &full));
	assert(mat == VP_MATRIX_BT2020 && !full);
	assert(vp_stream_color_space1(D3DDDI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P2020, &mat, &full));
	assert(mat == VP_MATRIX_BT2020 && full);
	assert(!vp_stream_color_space1(D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, &mat, &full));
}

static void test_conversions(void)
{
	assert(vp_input_format_ok(DXGI_FORMAT_NV12) && vp_input_format_ok(DXGI_FORMAT_P010));
	assert(!vp_output_format_ok(DXGI_FORMAT_NV12) && !vp_output_format_ok(DXGI_FORMAT_P010));
	assert(!vp_input_format_ok(DXGI_FORMAT_P016) && !vp_input_format_ok(DXGI_FORMAT_YUY2));

	const DXGI_FORMAT yuvs[] = { DXGI_FORMAT_NV12, DXGI_FORMAT_P010 };
	for (int i = 0; i < 2; ++i) {
		DXGI_FORMAT f = yuvs[i];
		// SDR BT.601 / BT.709 -> SDR RGB P709 works; cross-space rejected.
		assert(vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
					       DXGI_FORMAT_B8G8R8A8_UNORM, D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P709));
		assert(vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
					       DXGI_FORMAT_B8G8R8A8_UNORM, D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P709));
		assert(vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
					       DXGI_FORMAT_R10G10B10A2_UNORM, D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P709));
		assert(!vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
						DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P709));
		assert(!vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
						DXGI_FORMAT_B8G8R8A8_UNORM, D3DDDI_COLOR_SPACE_RGB_FULL_G10_NONE_P709));
		assert(!vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
						DXGI_FORMAT_B8G8R8A8_UNORM, D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020));

		// BT.2020 G22 -> BT.2020 G22 only (no gamut conversion to P709).
		assert(vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P2020,
					       DXGI_FORMAT_R10G10B10A2_UNORM, D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020));
		assert(vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_TOPLEFT_P2020,
					       DXGI_FORMAT_R16G16B16A16_FLOAT, D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020));
		assert(!vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P2020,
						DXGI_FORMAT_B8G8R8A8_UNORM, D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P709));

		// BT.2020 PQ -> BT.2020 PQ (matrix only); PQ -> SDR / linear / G22 / sRGB refused (no tone mapping).
		assert(vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
					       DXGI_FORMAT_R10G10B10A2_UNORM, D3DDDI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020));
		assert(vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G2084_TOPLEFT_P2020,
					       DXGI_FORMAT_R16G16B16A16_FLOAT, D3DDDI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020));
		assert(!vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
						DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, D3DDDI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020));
		assert(!vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
						DXGI_FORMAT_B8G8R8A8_UNORM, D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P709));
		assert(!vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
						DXGI_FORMAT_R16G16B16A16_FLOAT, D3DDDI_COLOR_SPACE_RGB_FULL_G10_NONE_P709));
		assert(!vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
						DXGI_FORMAT_R10G10B10A2_UNORM, D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020));

		// BT.2020 HLG -> refused for every output space.
		for (int out_cs = 0; out_cs <= 25; ++out_cs) {
			assert(!vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_STUDIO_GHLG_TOPLEFT_P2020,
							DXGI_FORMAT_R10G10B10A2_UNORM, (D3DDDI_COLOR_SPACE_TYPE)out_cs));
			assert(!vp_conversion_supported(f, D3DDDI_COLOR_SPACE_YCBCR_FULL_GHLG_TOPLEFT_P2020,
							DXGI_FORMAT_B8G8R8A8_UNORM, (D3DDDI_COLOR_SPACE_TYPE)out_cs));
		}
	}

	// RGB -> RGB identity in full-range spaces only.
	assert(vp_conversion_supported(DXGI_FORMAT_B8G8R8A8_UNORM, D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
				       DXGI_FORMAT_R8G8B8A8_UNORM, D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P709));
	assert(vp_conversion_supported(DXGI_FORMAT_R10G10B10A2_UNORM, D3DDDI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
				       DXGI_FORMAT_R16G16B16A16_FLOAT, D3DDDI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020));
	assert(!vp_conversion_supported(DXGI_FORMAT_R10G10B10A2_UNORM, D3DDDI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
					DXGI_FORMAT_B8G8R8A8_UNORM, D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P709));
	assert(!vp_conversion_supported(DXGI_FORMAT_B8G8R8A8_UNORM, D3DDDI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P709,
					DXGI_FORMAT_B8G8R8A8_UNORM, D3DDDI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P709));
	assert(!vp_conversion_supported(DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, D3DDDI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
					DXGI_FORMAT_R10G10B10A2_UNORM, D3DDDI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020));
}

int main(void)
{
	test_matrices();
	test_stream_cs1();
	test_conversions();
	puts("Video processor P010/NV12 matrices and colour-space checks passed.");
	return 0;
}
