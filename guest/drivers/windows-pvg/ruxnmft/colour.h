/* SPDX-License-Identifier: MIT */
#ifndef RUXNMFT_COLOUR_H
#define RUXNMFT_COLOUR_H

/* The colours travel with the picture. The next key frame can change them while pictures
 * from the previous sequence still wait in the output queue. */
struct mf_colour {
	UINT32 range, matrix, primaries, transfer;
};

static struct mf_colour input_colour(IMFMediaType *type)
{
	struct mf_colour c = {0};
	IMFMediaType_GetUINT32(type, &MF_MT_VIDEO_NOMINAL_RANGE, &c.range);
	IMFMediaType_GetUINT32(type, &MF_MT_YUV_MATRIX, &c.matrix);
	IMFMediaType_GetUINT32(type, &MF_MT_VIDEO_PRIMARIES, &c.primaries);
	IMFMediaType_GetUINT32(type, &MF_MT_TRANSFER_FUNCTION, &c.transfer);
	return c;
}

static struct mf_colour output_colour(struct mf_colour c, uint32_t codec, struct video_colour stream)
{
	if (codec == VDEC_CODEC_H264 || codec == VDEC_CODEC_HEVC) {
		c.range = MFNominalRange_16_235; /* VideoToolbox converts full range for these two. */
		return c;
	}
	if (stream.range_known || !c.range)
		c.range = stream.full ? MFNominalRange_0_255 : MFNominalRange_16_235;
	switch (stream.matrix) {
	case 1: c.matrix = MFVideoTransferMatrix_BT709; break;
	case 5: case 6: c.matrix = MFVideoTransferMatrix_BT601; break;
	case 7: c.matrix = MFVideoTransferMatrix_SMPTE240M; break;
	case 9: case 10: c.matrix = MFVideoTransferMatrix_BT2020_10; break;
	}
	/* A VP9 key frame has just a colour space. Keep explicit primaries and transfer
	 * from the container, in particular PQ or HLG for BT.2020. */
	if (codec != VDEC_CODEC_VP9 || !c.primaries) {
		switch (stream.primaries) {
		case 1: c.primaries = MFVideoPrimaries_BT709; break;
		case 4: c.primaries = MFVideoPrimaries_BT470_2_SysM; break;
		case 5: c.primaries = MFVideoPrimaries_BT470_2_SysBG; break;
		case 6: c.primaries = MFVideoPrimaries_SMPTE170M; break;
		case 7: c.primaries = MFVideoPrimaries_SMPTE240M; break;
		case 9: c.primaries = MFVideoPrimaries_BT2020; break;
		case 10: c.primaries = MFVideoPrimaries_XYZ; break;
		case 11: c.primaries = MFVideoPrimaries_DCI_P3; break;
		case 22: c.primaries = MFVideoPrimaries_EBU3213; break;
		}
	}
	if (codec != VDEC_CODEC_VP9 || !c.transfer) {
		switch (stream.transfer) {
		case 1: case 6: c.transfer = MFVideoTransFunc_709; break;
		case 4: c.transfer = MFVideoTransFunc_22; break;
		case 5: c.transfer = MFVideoTransFunc_28; break;
		case 7: c.transfer = MFVideoTransFunc_240M; break;
		case 8: c.transfer = MFVideoTransFunc_10; break;
		case 9: c.transfer = MFVideoTransFunc_Log_100; break;
		case 10: c.transfer = MFVideoTransFunc_Log_316; break;
		case 13: c.transfer = MFVideoTransFunc_sRGB; break;
		case 14: case 15: c.transfer = MFVideoTransFunc_2020; break;
		case 16: c.transfer = MFVideoTransFunc_2084; break;
		case 17: c.transfer = MFVideoTransFunc_26; break;
		case 18: c.transfer = MFVideoTransFunc_HLG; break;
		}
	}
	return c;
}

static void set_colour(IMFMediaType *mt, struct mf_colour c)
{
	IMFMediaType_SetUINT32(mt, &MF_MT_VIDEO_NOMINAL_RANGE, c.range);
	if (c.matrix) IMFMediaType_SetUINT32(mt, &MF_MT_YUV_MATRIX, c.matrix);
	if (c.primaries) IMFMediaType_SetUINT32(mt, &MF_MT_VIDEO_PRIMARIES, c.primaries);
	if (c.transfer) IMFMediaType_SetUINT32(mt, &MF_MT_TRANSFER_FUNCTION, c.transfer);
}

#endif
