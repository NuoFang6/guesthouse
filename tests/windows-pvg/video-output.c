// SPDX-License-Identifier: MIT
#include <assert.h>
#include <stdio.h>
#include "../../guest/drivers/windows-pvg/ruxnmft/bitstream.h"
#include "../../guest/drivers/windows-pvg/ruxnmft/nv12.h"

// Stand in for a media type with four attributes. Distinct names suffice for the mapping tests.
typedef uint32_t UINT32;
typedef struct { UINT32 values[4]; } IMFMediaType;
static const unsigned MF_MT_VIDEO_NOMINAL_RANGE = 0, MF_MT_YUV_MATRIX = 1,
	MF_MT_VIDEO_PRIMARIES = 2, MF_MT_TRANSFER_FUNCTION = 3;
#define IMFMediaType_GetUINT32(mt, key, value) (*(value) = (mt)->values[*(key)])
#define IMFMediaType_SetUINT32(mt, key, value) ((mt)->values[*(key)] = (value))
enum {
	MFNominalRange_16_235 = 1, MFNominalRange_0_255,
	MFVideoTransferMatrix_BT709, MFVideoTransferMatrix_BT601, MFVideoTransferMatrix_SMPTE240M,
	MFVideoTransferMatrix_BT2020_10,
	MFVideoPrimaries_BT709, MFVideoPrimaries_BT470_2_SysM, MFVideoPrimaries_BT470_2_SysBG,
	MFVideoPrimaries_SMPTE170M, MFVideoPrimaries_SMPTE240M, MFVideoPrimaries_BT2020,
	MFVideoPrimaries_XYZ, MFVideoPrimaries_DCI_P3, MFVideoPrimaries_EBU3213,
	MFVideoTransFunc_709, MFVideoTransFunc_22, MFVideoTransFunc_28, MFVideoTransFunc_240M,
	MFVideoTransFunc_10, MFVideoTransFunc_Log_100, MFVideoTransFunc_Log_316, MFVideoTransFunc_sRGB,
	MFVideoTransFunc_2020, MFVideoTransFunc_2084, MFVideoTransFunc_26, MFVideoTransFunc_HLG,
};
#include "../../guest/drivers/windows-pvg/ruxnmft/colour.h"

static void colour(void)
{
	IMFMediaType in = {{MFNominalRange_0_255, MFVideoTransferMatrix_BT601,
			    MFVideoPrimaries_BT2020, MFVideoTransFunc_2084}}, out = {0};
	struct mf_colour c = input_colour(&in);
	struct video_colour unknown = {0}, bt709 = {1, 1, 1, true, false};
	set_colour(&out, output_colour(c, VDEC_CODEC_AV1, unknown));
	assert(!memcmp(&in, &out, sizeof(out)));
	set_colour(&out, output_colour(c, VDEC_CODEC_AV1, bt709));
	assert(out.values[0] == MFNominalRange_16_235 && out.values[1] == MFVideoTransferMatrix_BT709);
	assert(out.values[2] == MFVideoPrimaries_BT709 && out.values[3] == MFVideoTransFunc_709);

	// VP9 has no transfer field. Its BT.2020 space must not overwrite the container's PQ.
	struct video_colour hdr = {9, 14, 9, true, false};
	set_colour(&out, output_colour(c, VDEC_CODEC_VP9, hdr));
	assert(out.values[0] == MFNominalRange_16_235 && out.values[1] == MFVideoTransferMatrix_BT2020_10);
	assert(out.values[2] == MFVideoPrimaries_BT2020 && out.values[3] == MFVideoTransFunc_2084);
	hdr.full = true;
	hdr.transfer = 18;
	set_colour(&out, output_colour(c, VDEC_CODEC_AV1, hdr));
	assert(out.values[0] == MFNominalRange_0_255 && out.values[3] == MFVideoTransFunc_HLG);
	assert(output_colour(c, VDEC_CODEC_HEVC, hdr).range == MFNominalRange_16_235);
	assert(output_colour(c, VDEC_CODEC_H264, hdr).range == MFNominalRange_16_235);
	assert(output_colour((struct mf_colour){0}, VDEC_CODEC_VP9, unknown).range == MFNominalRange_16_235);
}

static void nv12(void)
{
	const uint8_t wire[] = {1,2,3, 4,5,6, 7,8,9, 10,11,12,13, 14,15,16,17};
	const uint8_t padded[] = {1,2,3,0, 4,5,6,0, 7,8,9,0, 10,11,12,13, 14,15,16,17};
	uint8_t dst[sizeof(padded) + 1];
	memset(dst, 0xff, sizeof(dst));
	assert(nv12_stride(3) == 4 && nv12_sample_bytes(3, 3) == sizeof(padded));
	nv12_copy(dst, wire, 3, 3, sizeof(wire));
	assert(!memcmp(dst, padded, sizeof(padded)) && dst[sizeof(padded)] == 0xff);
	assert(nv12_stride(193) == 194 && nv12_sample_bytes(193, 129) == 194 * (129 + 65));
	assert(nv12_stride(4) == 4 && nv12_sample_bytes(4, 2) == 12);
	nv12_copy(dst, wire, 4, 2, 12);
	assert(!memcmp(dst, wire, 12));
}

int main(void)
{
	colour();
	nv12();
	puts("Windows decoder colour attributes and NV12 strides passed.");
	return 0;
}
