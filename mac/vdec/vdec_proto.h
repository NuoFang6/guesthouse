/* SPDX-License-Identifier: MIT */
#ifndef RUXN_VDEC_PROTO_H
#define RUXN_VDEC_PROTO_H

#include <stdint.h>

#define VDEC_MAGIC 0x43454456u /* 'VDEC' */

enum vdec_codec {
	VDEC_CODEC_H264 = 1,
	VDEC_CODEC_HEVC = 2,
};

enum vdec_cmd {
	VDEC_CMD_OPEN = 1,
	VDEC_CMD_DECODE = 2,
	VDEC_CMD_FLUSH = 3,
	VDEC_CMD_CLOSE = 4,
	/* Only after VDEC_FEAT_DISPLAY_ORDER was granted: every frame still held for reordering,
	 * as FRAME* then DONE (end of stream, or before a seek that keeps them). An older vdec
	 * does not answer it, so a guest sends it only when the feature bit came back. */
	VDEC_CMD_DRAIN = 5,

	VDEC_RSP_OK = 0x81,
	VDEC_RSP_FRAME = 0x82,
	VDEC_RSP_DONE = 0x83,
	VDEC_RSP_ERR = 0x84,
	VDEC_RSP_LZ4 = 0x85,
};

/*
 * OPEN: session_id carries the guest's VDEC_OPEN_* flags (0 from older guests, and ignored by an
 * older vdec); the OK reply's extra carries the VDEC_FEAT_* it granted (0 from an older vdec).
 *
 * VDEC_OPEN_DISPLAY_ORDER: frames come back in presentation order. A DECODE then answers with
 * zero or more FRAMEs before its DONE (a frame waits until no frame decoded later can come
 * before it), DRAIN returns the rest, FLUSH drops them. Without it a DECODE answers with the
 * frames of that access unit, in decode order, as before.
 *
 * DECODE: pts is the access unit's presentation time, extra its duration in the same unit (0 if
 * unknown). Older peers may use duration as an early display hint. Presentation order
 * must also work with repeated timestamps and nominal durations.
 */
#define VDEC_OPEN_DISPLAY_ORDER 0x1u
#define VDEC_FEAT_DISPLAY_ORDER 0x1u
/* With this bit a FRAME may instead be LZ4, one raw block of exactly the same NV12
 * bytes. Strides and PTS are unchanged. Each frame can fall back independently. */
#define VDEC_OPEN_LZ4 0x2u
#define VDEC_FEAT_LZ4 0x2u
/* Only with LZ4 negotiated: DECODE.w bit 0 requests raw replies for this call.
 * The guest measures actual payload reads, excluding decode and presentation. */
#define VDEC_DECODE_RAW 0x1u
/* The guest's port has one owner at a time. With this bit an OPEN ends every session the
 * connection still has (those of an owner that went away without CLOSE), and the OK reply carries
 * VDEC_FEAT_RESET and the OPEN's pts, so that a reply left for the owner before is not taken for
 * this one. An older vdec ignores the bit and answers pts 0 without the feature. */
#define VDEC_OPEN_RESET 0x4u
#define VDEC_FEAT_RESET 0x4u
/* ERR.extra: 1 OPEN without a free session or with an unknown codec, 2 unknown session, 3 the
 * access unit was not decoded, 4 unknown command, and with VDEC_ERR_TOO_LARGE the parameter sets
 * ask for a picture beyond VDEC_MAX_SIDE or beyond what the connection's decoders may hold. */
#define VDEC_ERR_TOO_LARGE 5u
#define VDEC_MAX_SIDE 8192u
/* Optional OPEN payload: Annex B sequence header (VPS, SPS and PPS).
 * Up to four sets per kind, including at most four start-code bytes each. */
#define VDEC_PS_COUNT 4u
#define VDEC_PS_BYTES 2048u
#define VDEC_MAX_HEADER (3u * VDEC_PS_COUNT * (4u + VDEC_PS_BYTES))
#define VDEC_MAX_AU (16u << 20)

struct vdec_msg_hdr {
	uint32_t magic;
	uint32_t cmd;
	uint32_t session_id;
	uint32_t payload_len;
	uint32_t pts_lo;
	uint32_t pts_hi;
	uint32_t w;
	uint32_t h;
	uint32_t extra;
};

#endif
