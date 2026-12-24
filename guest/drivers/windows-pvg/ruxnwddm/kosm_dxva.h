// SPDX-License-Identifier: MIT
// Windows kernel-ring form of KOSM_OP_VDEC_IMPORT. The context-ring
// form and the definitions in Mesa's kosm_protocol.h stay unchanged.
#ifndef RUXN_KOSM_DXVA_H
#define RUXN_KOSM_DXVA_H

// DVX3. A successful zero-surface probe also fences earlier imports.
#define KOSM_DXVA_VERSION 0x33585644u
#define KOSM_DXVA_DONE 1u
#define KOSM_DXVA_REFUSED 2u
#define KOSM_DXVA_FAILED 3u
#define KOSM_DXVA_NV12 0u
#define KOSM_DXVA_P010 1u

struct kosm_dxva_plane {
	uint32_t region, serial, offset, pitch;
};

struct kosm_dxva_import {
	uint32_t hdr, version;
	uint64_t sequence; // low two bits for the result in the kernel block
	uint64_t stamp;
	uint32_t open_serial, surface, iosurface_id, width, height, format;
	struct kosm_dxva_plane plane[2];
};

// The destination is a mapped staging resource. Metal writes only the
// picture's rows, starting at an offset within the buffer. Each plane
// must fit the 16384-sample row limit on earlier Apple GPUs.
static inline int kosm_dxva_fits(uint64_t capacity, uint32_t offset, uint32_t pitch,
				 uint32_t width, uint32_t height, unsigned plane, uint32_t format)
{
	if ((format != KOSM_DXVA_NV12 && format != KOSM_DXVA_P010) || plane > 1 ||
	    !width || !height || width > 8192 || height > 8192)
		return 0;
	uint32_t bpc = format == KOSM_DXVA_P010 ? 2u : 1u;
	uint32_t texel = bpc * (plane ? 2u : 1u);
	uint32_t row = (plane ? (width + 1u) & ~1u : width) * bpc;
	uint32_t rows = plane ? (height + 1u) / 2u : height;
	return pitch >= row && pitch <= 16384u * texel && !((pitch | offset) & 3u) &&
	       offset <= capacity && (uint64_t)pitch * rows <= capacity - offset;
}
#endif
