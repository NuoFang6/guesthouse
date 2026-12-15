// SPDX-License-Identifier: GPL-2.0-or-later
#import <CoreFoundation/CoreFoundation.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <VideoToolbox/VideoToolbox.h>

#include <compression.h>
#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

#ifdef VDEC_TIMING
/* Measurement build only (mac/vdec/build.sh never sets it): per frame, the decoder's time from
 * submit to output callback, the NV12 copy and the socket write, in nanoseconds, written to stderr
 * as "vdec-timing" lines when the session closes. */
#include <mach/mach_time.h>
#define VDEC_TIMING_MAX 8192
struct vdec_timing {
	uint64_t submit, callback, copied, written, waited;
};
#endif

#include "vdec_proto.h"

#define MAX_SESSIONS 16
#define MAX_PS_COUNT 4
#define MAX_PS_BYTES 2048
#define MAX_PAYLOAD VDEC_MAX_AU
/* Frames a session holds back for display order: the most any H.264 or HEVC stream may need
 * (a DPB of 16). Held frames are packed NV12, 3.1 MB at 1920x1080, 12.4 MB at 3840x2160. */
#define MAX_HELD 16
/* All sessions of a connection together hold at most this much (20 frames of 3840x2160). A
 * stream beyond it loses display order before the Mac loses memory. */
#define MAX_HELD_BYTES ((size_t)256 << 20)
/* Lines a connection may write to the log about what a guest sent. */
#define MAX_GUEST_LINES 64

struct vdec_ps {
	uint8_t data[MAX_PS_BYTES];
	size_t len;
	int id; /* its parameter-set id, -1 if it could not be read */
};

/* A decoded frame waiting for its turn in presentation order. */
struct vdec_held {
	uint8_t *nv12;
	size_t bytes;
	uint32_t w, h;
	int64_t pts;  /* the guest's sample time, which may be negative */
	uint64_t dur; /* as the guest gave it with the access unit, 0 if not */
};

struct vdec_session {
	bool active;
	uint32_t id;
	uint32_t codec;
	uint32_t width;
	uint32_t height;
	struct vdec_ps vps[MAX_PS_COUNT];
	size_t nvps;
	struct vdec_ps sps[MAX_PS_COUNT];
	size_t nsps;
	struct vdec_ps pps[MAX_PS_COUNT];
	size_t npps;
	bool params_dirty;
	CMFormatDescriptionRef fmt;
	VTDecompressionSessionRef dec;
	int sock_fd;
	int send_err;
	/* Display order (the guest asked for it at OPEN): decoded frames wait in held[], sorted by
	 * presentation time (decode order among equal times). The earliest leaves when more than
	 * `reorder` wait, or at once when it starts where the last frame out ended (its time is the
	 * last one's time plus duration, so nothing can come between). DRAIN empties held[], FLUSH
	 * drops it. */
	bool display_order;
	bool lz4, prefer_raw;
	uint64_t frame_count, nv12_bytes, payload_bytes;
	uint32_t reorder;
	struct vdec_held held[MAX_HELD];
	size_t nheld;
	uint64_t cur_dur;      /* duration of the access unit being decoded */
	int64_t last_out_pts;
	uint64_t last_out_dur;
	bool any_out;
	bool trust_dur;        /* cleared once a frame came after its turn */
	bool cur_idr;          /* the access unit being decoded is an IDR or BLA */
	uint32_t logged_reorder; /* the depth last written to the log, UINT32_MAX before the first */
	uint32_t late;
#ifdef VDEC_TIMING
	struct vdec_timing *timing;
	size_t ntiming;
#endif
};

static volatile sig_atomic_t g_stop = 0;
/* One connection at a time: both are reset when a client connects. */
static size_t g_held_bytes;
static unsigned g_guest_lines;

static void on_sig(int sig) {
	(void)sig;
	g_stop = 1;
}

static bool write_all(int fd, const void *buf, size_t len) {
	const uint8_t *p = buf;
	while (len > 0) {
		ssize_t n = write(fd, p, len);
		if (n < 0) {
			if (errno == EINTR) continue;
			return false;
		}
		p += n;
		len -= (size_t)n;
	}
	return true;
}

static bool read_all(int fd, void *buf, size_t len) {
	uint8_t *p = buf;
	while (len > 0) {
		ssize_t n = read(fd, p, len);
		if (n == 0) return false;
		if (n < 0) {
			if (errno == EINTR) continue;
			return false;
		}
		p += n;
		len -= (size_t)n;
	}
	return true;
}

static bool send_hdr(int fd, uint32_t cmd, uint32_t sid, uint32_t payload_len,
		     uint64_t pts, uint32_t w, uint32_t h, uint32_t extra) {
	struct vdec_msg_hdr hdr = {
		.magic = VDEC_MAGIC,
		.cmd = cmd,
		.session_id = sid,
		.payload_len = payload_len,
		.pts_lo = (uint32_t)(pts & 0xffffffffu),
		.pts_hi = (uint32_t)(pts >> 32),
		.w = w,
		.h = h,
		.extra = extra,
	};
	return write_all(fd, &hdr, sizeof(hdr));
}

/* The frame as packed NV12 (strides dropped), as the guest takes it; NULL if it cannot be read. */
static uint8_t *frame_pack(CVPixelBufferRef pb, size_t *w_out, size_t *h_out, size_t *bytes_out) {
	if (CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess)
		return NULL;
	size_t w = CVPixelBufferGetWidth(pb);
	size_t h = CVPixelBufferGetHeight(pb);
	size_t uv_h = (h + 1) / 2;
	size_t y_bytes = w * h;
	size_t uv_bytes = w * uv_h;
	size_t total = y_bytes + uv_bytes;
	const uint8_t *y_src = CVPixelBufferGetBaseAddressOfPlane(pb, 0);
	size_t y_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0);
	const uint8_t *uv_src = CVPixelBufferGetBaseAddressOfPlane(pb, 1);
	size_t uv_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 1);
	/* The rows below are read by the buffer's width and height; read them only from two planes
	 * that hold that many rows of at least that many bytes. */
	bool fits = w && h && w <= VDEC_MAX_SIDE && h <= VDEC_MAX_SIDE &&
		    CVPixelBufferGetPlaneCount(pb) == 2 && y_src && uv_src && y_stride >= w && uv_stride >= w &&
		    CVPixelBufferGetHeightOfPlane(pb, 0) >= h && CVPixelBufferGetHeightOfPlane(pb, 1) >= uv_h;
	uint8_t *packed = fits ? malloc(total) : NULL;
	if (packed) {
		for (size_t row = 0; row < h; row++)
			memcpy(packed + row * w, y_src + row * y_stride, w);
		for (size_t row = 0; row < uv_h; row++)
			memcpy(packed + y_bytes + row * w, uv_src + row * uv_stride, w);
	}
	CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
	*w_out = w;
	*h_out = h;
	*bytes_out = total;
	return packed;
}

static void frame_write(struct vdec_session *s, int64_t pts, uint64_t dur, size_t w, size_t h,
			const uint8_t *nv12, size_t bytes) {
	if (s->send_err) return;
	uint32_t extra = ((uint32_t)w & 0xffffu) | (((uint32_t)w & 0xffffu) << 16);
	/* The guest serial driver consumes each frame in thousands of small transfers.
	 * Limit temporary space to one block and skip compression unless it saves at least 1/8. */
	s->frame_count++;
	s->nv12_bytes += bytes;
	uint32_t cmd = VDEC_RSP_FRAME;
	size_t capacity = bytes - bytes / 8;
	uint8_t *block = s->lz4 && !s->prefer_raw ? malloc(capacity) : NULL;
	if (block) {
		size_t n = compression_encode_buffer(block, capacity, nv12, bytes, NULL, COMPRESSION_LZ4_RAW);
		if (n > 0) {
			cmd = VDEC_RSP_LZ4;
			nv12 = block;
			bytes = n;
		}
	}
	s->payload_bytes += bytes;
	if (!send_hdr(s->sock_fd, cmd, s->id, (uint32_t)bytes, (uint64_t)pts, (uint32_t)w, (uint32_t)h, extra) ||
	    !write_all(s->sock_fd, nv12, bytes))
		s->send_err = 1;
	free(block);
#ifdef VDEC_TIMING
	/* In display order held frames are written after the DECODE's slot was closed: they count
	 * for that DECODE (the last one written). */
	size_t slot = s->display_order && s->ntiming > 0 ? s->ntiming - 1 : s->ntiming;
	if (s->timing && slot < VDEC_TIMING_MAX) s->timing[slot].written = mach_absolute_time();
#endif
	s->last_out_pts = pts;
	s->last_out_dur = dur;
	s->any_out = true;
}

/* Writes the earliest held frames until at most `keep` wait. */
static void held_emit(struct vdec_session *s, size_t keep) {
	while (s->nheld > keep) {
		struct vdec_held f = s->held[0];
		s->nheld--;
		g_held_bytes -= f.bytes;
		memmove(&s->held[0], &s->held[1], sizeof(s->held[0]) * s->nheld);
		frame_write(s, f.pts, f.dur, f.w, f.h, f.nv12, f.bytes);
		free(f.nv12);
	}
}

/* Writes what may leave now: beyond the depth, and the earliest frames while each one starts
 * where the one before it ended (within an eighth of a duration, for times rounded to 100 ns). */
static void held_release(struct vdec_session *s) {
	held_emit(s, s->reorder);
	while (s->nheld > 0 && s->trust_dur && s->any_out && s->last_out_dur > 0 && !s->send_err) {
		/* unsigned, so that no time a guest sends can overflow */
		uint64_t next = (uint64_t)s->last_out_pts + s->last_out_dur, at = (uint64_t)s->held[0].pts;
		uint64_t off = (int64_t)(at - next) < 0 ? next - at : at - next;
		if (off > s->last_out_dur / 8) break;
		held_emit(s, s->nheld - 1);
	}
}

static void held_drop(struct vdec_session *s) {
	for (size_t i = 0; i < s->nheld; i++) {
		g_held_bytes -= s->held[i].bytes;
		free(s->held[i].nv12);
	}
	s->nheld = 0;
	s->any_out = false;
	/* what comes next may start anywhere (a seek): durations count again */
	s->trust_dur = true;
	s->late = 0;
}

/* Keeps held[] sorted by presentation time, decode order among equal times. Takes nv12. */
static void held_insert(struct vdec_session *s, uint8_t *nv12, size_t bytes, size_t w, size_t h, int64_t pts) {
	if (s->any_out && pts < s->last_out_pts && s->cur_idr) {
		/* Time starts again at an IDR or BLA (a loop, a splice): everything before it has
		 * left already, so nothing is late; the chain of durations starts anew. */
		s->any_out = false;
	} else if (s->any_out && pts < s->last_out_pts) {
		/* The stream reorders deeper than its parameter sets said: this frame leaves late,
		 * and the next ones wait one frame longer. */
		if (s->late++ == 0 && g_guest_lines < MAX_GUEST_LINES) {
			g_guest_lines++;
			fprintf(stderr, "guesthouse-vdec: session %u: a frame came after its turn\n", s->id);
		}
		if (s->reorder < MAX_HELD - 1) s->reorder++;
		s->trust_dur = false;
	}
	if (s->nheld == MAX_HELD) held_emit(s, MAX_HELD - 1);
	size_t i = s->nheld;
	while (i > 0 && s->held[i - 1].pts > pts) i--;
	memmove(&s->held[i + 1], &s->held[i], sizeof(s->held[0]) * (s->nheld - i));
	s->held[i] = (struct vdec_held){ .nv12 = nv12, .bytes = bytes, .w = (uint32_t)w, .h = (uint32_t)h,
					 .pts = pts, .dur = s->cur_dur };
	s->nheld++;
	g_held_bytes += bytes;
	/* Over the connection's budget: this session's earliest frames leave now. Either that
	 * brings the total back under it or this session holds nothing, so the total stays
	 * bounded by the budget whatever the other sessions hold. */
	while (g_held_bytes > MAX_HELD_BYTES && s->nheld > 0) held_emit(s, s->nheld - 1);
}

static void dec_callback(void *decompressionOutputRefCon, void *sourceFrameRefCon,
			 OSStatus status, VTDecodeInfoFlags infoFlags,
			 CVImageBufferRef imageBuffer, CMTime pts, CMTime dur) {
	struct vdec_session *s = decompressionOutputRefCon;
	(void)sourceFrameRefCon;
	(void)infoFlags;
	(void)dur;
	if (status != noErr || !imageBuffer) s->send_err = 1;
	if (s->send_err) return;
#ifdef VDEC_TIMING
	struct vdec_timing *tm = s->timing && s->ntiming < VDEC_TIMING_MAX ? &s->timing[s->ntiming] : NULL;
	if (tm) tm->callback = mach_absolute_time();
#endif
	size_t w = 0, h = 0, total = 0;
	uint8_t *packed = frame_pack((CVPixelBufferRef)imageBuffer, &w, &h, &total);
	if (!packed) { s->send_err = 1; return; }
#ifdef VDEC_TIMING
	if (tm) tm->copied = mach_absolute_time();
#endif
	int64_t pts_val = CMTIME_IS_VALID(pts) ? pts.value : 0;
	if (s->display_order) {
		held_insert(s, packed, total, w, h, pts_val);
		return;
	}
	frame_write(s, pts_val, 0, w, h, packed, total);
	free(packed);
}

static void session_destroy(struct vdec_session *s) {
	if (s->lz4 && s->frame_count && g_guest_lines < MAX_GUEST_LINES) {
		g_guest_lines++;
		fprintf(stderr, "guesthouse-vdec: session %u: %llu frames, %llu NV12 bytes, %llu payload bytes\n",
			s->id, (unsigned long long)s->frame_count, (unsigned long long)s->nv12_bytes,
			(unsigned long long)s->payload_bytes);
	}
#ifdef VDEC_TIMING
	if (s->timing) {
		mach_timebase_info_data_t tb;
		mach_timebase_info(&tb);
		for (size_t i = 0; i < s->ntiming; i++) {
			const struct vdec_timing *t = &s->timing[i];
			if (!t->callback || !t->written || t->written < t->copied) continue;
			fprintf(stderr, "vdec-timing %zu decode_ns %llu copy_ns %llu write_ns %llu call_ns %llu\n", i,
				(unsigned long long)((t->callback - t->submit) * tb.numer / tb.denom),
				(unsigned long long)((t->copied - t->callback) * tb.numer / tb.denom),
				(unsigned long long)((t->written - t->copied) * tb.numer / tb.denom),
				(unsigned long long)((t->waited - t->submit) * tb.numer / tb.denom));
		}
		free(s->timing);
	}
#endif
	if (s->dec) {
		VTDecompressionSessionWaitForAsynchronousFrames(s->dec);
		VTDecompressionSessionInvalidate(s->dec);
		CFRelease(s->dec);
		s->dec = NULL;
	}
	if (s->fmt) {
		CFRelease(s->fmt);
		s->fmt = NULL;
	}
	held_drop(s);
	memset(s, 0, sizeof(*s));
}

/* A set with the id of a stored one replaces it (a stream that changes resolution sends new
 * sets under the old ids; the format description must not hold both). The newest set is last. */
static bool ps_store(struct vdec_ps *arr, size_t *count, const uint8_t *nal, size_t len, int id) {
	if (len > MAX_PS_BYTES) return false;
	for (size_t i = 0; i < *count; i++) {
		if (arr[i].len == len && memcmp(arr[i].data, nal, len) == 0)
			return false;
	}
	for (size_t i = 0; id >= 0 && i < *count; i++) {
		if (arr[i].id == id) {
			memmove(&arr[i], &arr[i + 1], sizeof(arr[0]) * (*count - i - 1));
			(*count)--;
			break;
		}
	}
	if (*count >= MAX_PS_COUNT) {
		memmove(&arr[0], &arr[1], sizeof(arr[0]) * (MAX_PS_COUNT - 1));
		*count = MAX_PS_COUNT - 1;
	}
	memcpy(arr[*count].data, nal, len);
	arr[*count].len = len;
	arr[*count].id = id;
	(*count)++;
	return true;
}

/* How deep a stream reorders, read from its sequence parameter set: the number of frames that may
 * come before a frame in decode order and after it in presentation order. */

struct rbsp {
	uint8_t b[MAX_PS_BYTES];
	size_t len;  /* bytes */
	size_t pos;  /* bits */
	bool bad;    /* read past the end */
};

/* The NAL without its emulation-prevention bytes (00 00 03 -> 00 00). */
static void rbsp_init(struct rbsp *r, const uint8_t *nal, size_t len) {
	size_t zeros = 0;
	r->len = 0;
	r->pos = 0;
	r->bad = false;
	for (size_t i = 0; i < len && r->len < sizeof(r->b); i++) {
		if (zeros >= 2 && nal[i] == 3) {
			zeros = 0;
			continue;
		}
		zeros = nal[i] == 0 ? zeros + 1 : 0;
		r->b[r->len++] = nal[i];
	}
}

static uint32_t rb_u(struct rbsp *r, unsigned n) {
	uint32_t v = 0;
	for (unsigned i = 0; i < n; i++) {
		if (r->pos >= r->len * 8) {
			r->bad = true;
			return 0;
		}
		v = (v << 1) | ((r->b[r->pos >> 3] >> (7 - (r->pos & 7))) & 1u);
		r->pos++;
	}
	return v;
}

static uint32_t rb_ue(struct rbsp *r) {
	unsigned zeros = 0;
	while (rb_u(r, 1) == 0) {
		if (r->bad || ++zeros > 31) {
			r->bad = true;
			return 0;
		}
	}
	return (uint32_t)(((uint64_t)1 << zeros) - 1 + rb_u(r, zeros));
}

static void h264_hrd_skip(struct rbsp *r) {
	uint32_t cpb_minus1 = rb_ue(r);
	if (r->bad || cpb_minus1 >= 32) {
		r->bad = true;
		return;
	}
	uint32_t cpb_cnt = cpb_minus1 + 1;
	rb_u(r, 8);
	for (uint32_t i = 0; i < cpb_cnt && !r->bad; i++) {
		rb_ue(r);
		rb_ue(r);
		rb_u(r, 1);
	}
	rb_u(r, 20);
}

/* H.264 (the NAL with its header): max_num_reorder_frames from the VUI when it is there; else 0 for
 * Baseline and the intra profiles, which have no B slices, and else what the standard infers, the
 * DPB size of the level (4 frames at 1920x1080 level 4.x, 5 at 3840x2160 level 5.1). -1: unreadable. */
static int sps_reorder_h264(const uint8_t *nal, size_t len) {
	struct rbsp *r = malloc(sizeof(*r));
	if (!r) return -1;
	rbsp_init(r, nal, len);
	rb_u(r, 8);
	uint32_t profile = rb_u(r, 8), constraints = rb_u(r, 8), level = rb_u(r, 8);
	rb_ue(r);
	if (profile == 100 || profile == 110 || profile == 122 || profile == 244 || profile == 44 ||
	    profile == 83 || profile == 86 || profile == 118 || profile == 128 || profile == 138 ||
	    profile == 139 || profile == 134 || profile == 135) {
		uint32_t chroma_format = rb_ue(r);
		if (chroma_format == 3) rb_u(r, 1);
		rb_ue(r);
		rb_ue(r);
		rb_u(r, 1);
		if (rb_u(r, 1)) {
			for (int i = 0; i < (chroma_format != 3 ? 8 : 12) && !r->bad; i++) {
				if (!rb_u(r, 1)) continue;
				int size = i < 6 ? 16 : 64, last = 8, next = 8;
				for (int j = 0; j < size && !r->bad; j++) {
					if (next != 0) {
						uint32_t ue = rb_ue(r);
						/* delta_scale is -128..127; anything else is not a
						 * stream, and must not reach the sum below */
						if (ue > 255) {
							r->bad = true;
							break;
						}
						int delta = (ue & 1) ? (int)((ue + 1) / 2) : -(int)(ue / 2);
						next = (last + delta + 256) % 256;
					}
					last = next == 0 ? last : next;
				}
			}
		}
	}
	rb_ue(r);
	uint32_t poc_type = rb_ue(r);
	if (poc_type == 0) {
		rb_ue(r);
	} else if (poc_type == 1) {
		rb_u(r, 1);
		rb_ue(r);
		rb_ue(r);
		uint32_t n = rb_ue(r);
		if (n > 255) r->bad = true;
		for (uint32_t i = 0; i < n && !r->bad; i++) rb_ue(r);
	}
	rb_ue(r);
	rb_u(r, 1);
	uint32_t mbs_w = rb_ue(r) + 1, map_h = rb_ue(r) + 1;
	uint32_t frame_mbs_only = rb_u(r, 1);
	if (!frame_mbs_only) rb_u(r, 1);
	rb_u(r, 1);
	if (rb_u(r, 1)) {
		rb_ue(r);
		rb_ue(r);
		rb_ue(r);
		rb_ue(r);
	}
	int reorder = -1;
	if (rb_u(r, 1)) { /* VUI */
		if (rb_u(r, 1) && rb_u(r, 8) == 255) rb_u(r, 32);
		if (rb_u(r, 1)) rb_u(r, 1);
		if (rb_u(r, 1)) {
			rb_u(r, 4);
			if (rb_u(r, 1)) rb_u(r, 24);
		}
		if (rb_u(r, 1)) {
			rb_ue(r);
			rb_ue(r);
		}
		if (rb_u(r, 1)) {
			rb_u(r, 32);
			rb_u(r, 32);
			rb_u(r, 1);
		}
		uint32_t nal_hrd = rb_u(r, 1);
		if (nal_hrd) h264_hrd_skip(r);
		uint32_t vcl_hrd = rb_u(r, 1);
		if (vcl_hrd) h264_hrd_skip(r);
		if (nal_hrd || vcl_hrd) rb_u(r, 1);
		rb_u(r, 1);
		if (rb_u(r, 1)) { /* bitstream_restriction */
			rb_u(r, 1);
			rb_ue(r);
			rb_ue(r);
			rb_ue(r);
			rb_ue(r);
			uint32_t n = rb_ue(r);
			rb_ue(r);
			if (!r->bad) reorder = n > MAX_HELD - 1 ? MAX_HELD - 1 : (int)n;
		}
	}
	bool bad = r->bad;
	free(r);
	if (reorder >= 0) return reorder;
	if (profile == 66 || ((constraints & 0x10u) && (profile == 44 || profile == 86 || profile == 100 ||
							 profile == 110 || profile == 122 || profile == 244)))
		return 0;
	if (bad && level == 0) return -1;
	static const struct { uint32_t level, mbs; } dpb[] = {
		{ 9, 396 }, { 10, 396 }, { 11, 900 }, { 12, 2376 }, { 13, 2376 }, { 20, 2376 }, { 21, 4752 },
		{ 22, 8100 }, { 30, 8100 }, { 31, 18000 }, { 32, 20480 }, { 40, 32768 }, { 41, 32768 },
		{ 42, 34816 }, { 50, 110400 }, { 51, 184320 }, { 52, 184320 }, { 60, 696320 }, { 61, 696320 },
		{ 62, 696320 },
	};
	uint64_t frame_mbs = (uint64_t)mbs_w * map_h * (frame_mbs_only ? 1 : 2);
	for (size_t i = 0; i < sizeof(dpb) / sizeof(dpb[0]); i++) {
		if (dpb[i].level == level && frame_mbs) {
			uint64_t n = dpb[i].mbs / frame_mbs;
			return n > MAX_HELD - 1 ? MAX_HELD - 1 : (int)n;
		}
	}
	return -1;
}

/* profile_tier_level of an HEVC SPS */
static void hevc_skip_ptl(struct rbsp *r, uint32_t max_sub) {
	rb_u(r, 32); /* general profile, tier and level: 96 bits */
	rb_u(r, 32);
	rb_u(r, 32);
	uint32_t prof_present = 0, level_present = 0;
	for (uint32_t i = 0; i < max_sub; i++) {
		prof_present |= rb_u(r, 1) << i;
		level_present |= rb_u(r, 1) << i;
	}
	if (max_sub > 0)
		for (uint32_t i = max_sub; i < 8; i++) rb_u(r, 2);
	for (uint32_t i = 0; i < max_sub; i++) {
		if (prof_present & (1u << i)) {
			rb_u(r, 32);
			rb_u(r, 32);
			rb_u(r, 24);
		}
		if (level_present & (1u << i)) rb_u(r, 8);
	}
}

/* HEVC (the NAL with its header): sps_max_num_reorder_pics of the highest sub-layer. -1: unreadable. */
static int sps_reorder_hevc(const uint8_t *nal, size_t len) {
	struct rbsp *r = malloc(sizeof(*r));
	if (!r) return -1;
	rbsp_init(r, nal, len);
	rb_u(r, 16);
	rb_u(r, 4);
	uint32_t max_sub = rb_u(r, 3);
	rb_u(r, 1);
	hevc_skip_ptl(r, max_sub);
	rb_ue(r);
	if (rb_ue(r) == 3) rb_u(r, 1);
	rb_ue(r);
	rb_ue(r);
	if (rb_u(r, 1)) {
		rb_ue(r);
		rb_ue(r);
		rb_ue(r);
		rb_ue(r);
	}
	rb_ue(r);
	rb_ue(r);
	rb_ue(r);
	uint32_t all_layers = rb_u(r, 1);
	uint32_t reorder = 0;
	for (uint32_t i = all_layers ? 0 : max_sub; i <= max_sub && !r->bad; i++) {
		rb_ue(r);
		reorder = rb_ue(r);
		rb_ue(r);
	}
	bool bad = r->bad;
	free(r);
	if (bad) return -1;
	return reorder > MAX_HELD - 1 ? MAX_HELD - 1 : (int)reorder;
}

/* The id of a parameter set (H.264 SPS 7 / PPS 8, HEVC VPS 32 / SPS 33 / PPS 34), -1 if unreadable. */
static int ps_id(uint32_t codec, uint8_t type, const uint8_t *nal, size_t len) {
	struct rbsp *r = malloc(sizeof(*r));
	if (!r) return -1;
	rbsp_init(r, nal, len);
	uint32_t id = 0;
	if (codec == VDEC_CODEC_H264) {
		rb_u(r, 8);
		if (type == 7) rb_u(r, 24);
		id = rb_ue(r);
	} else {
		rb_u(r, 16);
		if (type == 32) {
			id = rb_u(r, 4);
		} else if (type == 33) {
			rb_u(r, 4);
			uint32_t max_sub = rb_u(r, 3);
			rb_u(r, 1);
			hevc_skip_ptl(r, max_sub);
			id = rb_ue(r);
		} else {
			id = rb_ue(r);
		}
	}
	bool bad = r->bad || id > 255;
	free(r);
	return bad ? -1 : (int)id;
}

/* The depth of the newest SPS; the deepest any stream may need if it cannot be read. */
static void session_reorder(struct vdec_session *s) {
	if (!s->nsps) return;
	const struct vdec_ps *sps = &s->sps[s->nsps - 1];
	int n = s->codec == VDEC_CODEC_H264 ? sps_reorder_h264(sps->data, sps->len)
					    : sps_reorder_hevc(sps->data, sps->len);
	uint32_t want = n < 0 ? MAX_HELD - 1 : (uint32_t)n;
	if (want != s->logged_reorder && g_guest_lines < MAX_GUEST_LINES) {
		g_guest_lines++;
		s->logged_reorder = want;
		fprintf(stderr, "guesthouse-vdec: session %u: %s, frames wait for %u later one(s)%s\n", s->id,
			s->codec == VDEC_CODEC_H264 ? "H.264" : "HEVC", want, n < 0 ? " (SPS not read)" : "");
	}
	s->reorder = want;
}

static bool ensure_decoder(struct vdec_session *s) {
	if (s->dec && !s->params_dirty) return true;
	if (!s->nsps || !s->npps) return false;
	if (s->codec == VDEC_CODEC_HEVC && !s->nvps) return false;

	CMVideoFormatDescriptionRef fmt = NULL;
	OSStatus st = noErr;
	if (s->codec == VDEC_CODEC_H264) {
		const uint8_t *ptrs[MAX_PS_COUNT * 2];
		size_t sizes[MAX_PS_COUNT * 2];
		size_t cnt = 0;
		for (size_t i = 0; i < s->nsps; i++) { ptrs[cnt] = s->sps[i].data; sizes[cnt++] = s->sps[i].len; }
		for (size_t i = 0; i < s->npps; i++) { ptrs[cnt] = s->pps[i].data; sizes[cnt++] = s->pps[i].len; }
		st = CMVideoFormatDescriptionCreateFromH264ParameterSets(kCFAllocatorDefault, cnt, ptrs, sizes, 4, &fmt);
	} else {
		const uint8_t *ptrs[MAX_PS_COUNT * 3];
		size_t sizes[MAX_PS_COUNT * 3];
		size_t cnt = 0;
		for (size_t i = 0; i < s->nvps; i++) { ptrs[cnt] = s->vps[i].data; sizes[cnt++] = s->vps[i].len; }
		for (size_t i = 0; i < s->nsps; i++) { ptrs[cnt] = s->sps[i].data; sizes[cnt++] = s->sps[i].len; }
		for (size_t i = 0; i < s->npps; i++) { ptrs[cnt] = s->pps[i].data; sizes[cnt++] = s->pps[i].len; }
		st = CMVideoFormatDescriptionCreateFromHEVCParameterSets(kCFAllocatorDefault, cnt, ptrs, sizes, 4, NULL, &fmt);
	}
	if (st != noErr || !fmt) return false;
	if (s->display_order) session_reorder(s);

	if (s->dec) {
		if (VTDecompressionSessionCanAcceptFormatDescription(s->dec, fmt)) {
			if (s->fmt) CFRelease(s->fmt);
			s->fmt = fmt;
			s->params_dirty = false;
			return true;
		}
		VTDecompressionSessionWaitForAsynchronousFrames(s->dec);
		VTDecompressionSessionInvalidate(s->dec);
		CFRelease(s->dec);
		s->dec = NULL;
	}
	if (s->fmt) CFRelease(s->fmt);
	s->fmt = fmt;

	NSDictionary *spec = @{
		(__bridge NSString *)kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder : @YES,
	};
	NSDictionary *attrs = @{
		(__bridge NSString *)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
		(__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{},
	};
	VTDecompressionOutputCallbackRecord cb = { .decompressionOutputCallback = dec_callback, .decompressionOutputRefCon = s };
	st = VTDecompressionSessionCreate(kCFAllocatorDefault, s->fmt,
					  (__bridge CFDictionaryRef)spec,
					  (__bridge CFDictionaryRef)attrs,
					  &cb, &s->dec);
	s->params_dirty = false;
	if (st == noErr && s->dec && s->display_order && g_guest_lines < MAX_GUEST_LINES) {
		CFTypeRef hardware = NULL;
		VTSessionCopyProperty(s->dec, kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder,
				      kCFAllocatorDefault, &hardware);
		g_guest_lines++;
		fprintf(stderr, "guesthouse-vdec: session %u: hardware %s\n", s->id,
			hardware == kCFBooleanTrue ? "yes" : hardware == kCFBooleanFalse ? "no" : "unknown");
		if (hardware) CFRelease(hardware);
	}
	return st == noErr && s->dec != NULL;
}

static size_t find_start_code(const uint8_t *buf, size_t len, size_t off, size_t *sc_len) {
	for (size_t i = off; i + 2 < len; i++) {
		if (buf[i] == 0 && buf[i + 1] == 0) {
			if (buf[i + 2] == 1) { *sc_len = 3; return i; }
			if (i + 3 < len && buf[i + 2] == 0 && buf[i + 3] == 1) { *sc_len = 4; return i; }
		}
	}
	*sc_len = 0;
	return len;
}

static bool parse_and_decode(struct vdec_session *s, const uint8_t *buf, size_t len, uint64_t pts, bool decode_vcl) {
	/* A unit behind a 3-byte start code grows by one byte (its 4-byte length), and every unit
	 * takes at least 4 bytes of the input, so the AVCC copy is at most len + len / 4. */
	uint8_t *avcc = decode_vcl ? malloc(len + len / 4 + 4) : NULL;
	if (decode_vcl && !avcc) return false;
	size_t avcc_len = 0;
	size_t pos = 0, sc_len = 0;
	bool idr = false;

	pos = find_start_code(buf, len, 0, &sc_len);
	while (pos < len) {
		size_t nal_start = pos + sc_len;
		size_t next_sc = 0;
		size_t nal_end = find_start_code(buf, len, nal_start, &next_sc);
		size_t nal_len = nal_end - nal_start;
		if (nal_len > 0) {
			const uint8_t *nal = buf + nal_start;
			bool is_ps = false;
			if (s->codec == VDEC_CODEC_H264) {
				uint8_t t = nal[0] & 0x1f;
				if (t == 7) { s->params_dirty |= ps_store(s->sps, &s->nsps, nal, nal_len, ps_id(s->codec, t, nal, nal_len)); is_ps = true; }
				else if (t == 8) { s->params_dirty |= ps_store(s->pps, &s->npps, nal, nal_len, ps_id(s->codec, t, nal, nal_len)); is_ps = true; }
				else if (t == 9) is_ps = true;
				else if (t == 5) idr = true;
			} else {
				uint8_t t = (nal[0] >> 1) & 0x3f;
				if (t == 32) { s->params_dirty |= ps_store(s->vps, &s->nvps, nal, nal_len, ps_id(s->codec, t, nal, nal_len)); is_ps = true; }
				else if (t == 33) { s->params_dirty |= ps_store(s->sps, &s->nsps, nal, nal_len, ps_id(s->codec, t, nal, nal_len)); is_ps = true; }
				else if (t == 34) { s->params_dirty |= ps_store(s->pps, &s->npps, nal, nal_len, ps_id(s->codec, t, nal, nal_len)); is_ps = true; }
				else if (t == 35) is_ps = true;
				else if (t >= 16 && t <= 20) idr = true; /* BLA, IDR */
			}
			if (!is_ps && decode_vcl && avcc) {
				uint32_t be_len = CFSwapInt32HostToBig((uint32_t)nal_len);
				memcpy(avcc + avcc_len, &be_len, 4);
				memcpy(avcc + avcc_len + 4, nal, nal_len);
				avcc_len += 4 + nal_len;
			}
		}
		pos = nal_end;
		sc_len = next_sc;
	}

	bool ok = true;
	if (decode_vcl && avcc_len > 0) {
		if (!ensure_decoder(s)) {
			free(avcc);
			return false;
		}
		/* Every frame decoded before an IDR or BLA is shown before it. */
		if (s->display_order && idr) held_emit(s, 0);
		s->cur_idr = idr;
		CMBlockBufferRef bb = NULL;
		OSStatus st = CMBlockBufferCreateWithMemoryBlock(kCFAllocatorDefault, avcc, avcc_len,
								 kCFAllocatorNull, NULL, 0, avcc_len, 0, &bb);
		if (st == noErr && bb) {
			CMSampleBufferRef sb = NULL;
			CMSampleTimingInfo ti = {
				.duration = kCMTimeInvalid,
				.presentationTimeStamp = CMTimeMake((int64_t)pts, 10000000),
				.decodeTimeStamp = kCMTimeInvalid,
			};
			st = CMSampleBufferCreateReady(kCFAllocatorDefault, bb, s->fmt, 1, 1, &ti, 1, &avcc_len, &sb);
			if (st == noErr && sb) {
#ifdef VDEC_TIMING
				if (!s->timing) s->timing = calloc(VDEC_TIMING_MAX, sizeof(*s->timing));
				if (s->timing && s->ntiming < VDEC_TIMING_MAX) s->timing[s->ntiming].submit = mach_absolute_time();
#endif
				st = VTDecompressionSessionDecodeFrame(s->dec, sb, 0, NULL, NULL);
				VTDecompressionSessionWaitForAsynchronousFrames(s->dec);
#ifdef VDEC_TIMING
				if (s->timing && s->ntiming < VDEC_TIMING_MAX) s->timing[s->ntiming++].waited = mach_absolute_time();
#endif
				CFRelease(sb);
			}
			CFRelease(bb);
			if (st != noErr) ok = false;
		} else {
			if (bb) CFRelease(bb);
			ok = false;
		}
		if (s->display_order) held_release(s);
	}
	free(avcc);
	return ok;
}

static void handle_client(int fd) {
	struct vdec_session sessions[MAX_SESSIONS];
	memset(sessions, 0, sizeof(sessions));
	uint32_t next_sid = 1;
	g_held_bytes = 0;
	g_guest_lines = 0;

	while (!g_stop) {
		struct vdec_msg_hdr hdr;
		if (!read_all(fd, &hdr, sizeof(hdr))) break;
		if (hdr.magic != VDEC_MAGIC || hdr.payload_len > MAX_PAYLOAD) break;

		uint8_t *payload = NULL;
		if (hdr.payload_len > 0) {
			payload = malloc(hdr.payload_len);
			if (!payload || !read_all(fd, payload, hdr.payload_len)) {
				free(payload);
				break;
			}
		}
		uint64_t pts = ((uint64_t)hdr.pts_hi << 32) | hdr.pts_lo;

		if (hdr.cmd == VDEC_CMD_OPEN) {
			struct vdec_session *slot = NULL;
			for (int i = 0; i < MAX_SESSIONS; i++) {
				if (!sessions[i].active) { slot = &sessions[i]; break; }
			}
			if (!slot || (hdr.extra != VDEC_CODEC_H264 && hdr.extra != VDEC_CODEC_HEVC)) {
				send_hdr(fd, VDEC_RSP_ERR, 0, 0, 0, 0, 0, 1);
				free(payload);
				continue;
			}
			memset(slot, 0, sizeof(*slot));
			slot->active = true;
			slot->id = next_sid++;
			slot->codec = hdr.extra;
			slot->width = hdr.w;
			slot->height = hdr.h;
			slot->sock_fd = fd;
			/* An older guest sends 0 here and keeps frames in decode order, one DECODE's own. */
			slot->lz4 = (hdr.session_id & VDEC_OPEN_LZ4) != 0;
			slot->display_order = (hdr.session_id & VDEC_OPEN_DISPLAY_ORDER) != 0;
			slot->trust_dur = true;
			slot->logged_reorder = UINT32_MAX;
			if (payload && hdr.payload_len > 0) {
				parse_and_decode(slot, payload, hdr.payload_len, 0, false);
				ensure_decoder(slot);
			}
			send_hdr(fd, VDEC_RSP_OK, slot->id, 0, 0, slot->width, slot->height,
				 (slot->display_order ? VDEC_FEAT_DISPLAY_ORDER : 0) | (slot->lz4 ? VDEC_FEAT_LZ4 : 0));
		} else {
			struct vdec_session *s = NULL;
			for (int i = 0; i < MAX_SESSIONS; i++) {
				if (sessions[i].active && sessions[i].id == hdr.session_id) { s = &sessions[i]; break; }
			}
			if (!s) {
				send_hdr(fd, VDEC_RSP_ERR, hdr.session_id, 0, 0, 0, 0, 2);
			} else if (hdr.cmd == VDEC_CMD_DECODE) {
				s->send_err = 0;
				s->prefer_raw = (hdr.w & VDEC_DECODE_RAW) != 0;
				s->cur_dur = s->display_order ? hdr.extra : 0;
				bool ok = payload && hdr.payload_len > 0
					  ? parse_and_decode(s, payload, hdr.payload_len, pts, true)
					  : true;
				if (!ok || s->send_err)
					send_hdr(fd, VDEC_RSP_ERR, s->id, 0, 0, 0, 0, 3);
				else
					send_hdr(fd, VDEC_RSP_DONE, s->id, 0, 0, 0, 0, 0);
			} else if (hdr.cmd == VDEC_CMD_DRAIN && s->display_order) {
				s->send_err = 0;
				if (s->dec) VTDecompressionSessionWaitForAsynchronousFrames(s->dec);
				held_emit(s, 0);
				s->any_out = false; /* what comes next may start anywhere (a seek) */
				s->trust_dur = true;
				s->late = 0;
				if (s->send_err)
					send_hdr(fd, VDEC_RSP_ERR, s->id, 0, 0, 0, 0, 3);
				else
					send_hdr(fd, VDEC_RSP_DONE, s->id, 0, 0, 0, 0, 0);
			} else if (hdr.cmd == VDEC_CMD_FLUSH) {
				/* A seek: frames still held are dropped, as an MFT drops its output. */
				if (s->dec) VTDecompressionSessionWaitForAsynchronousFrames(s->dec);
				held_drop(s);
				send_hdr(fd, VDEC_RSP_DONE, s->id, 0, 0, 0, 0, 0);
			} else if (hdr.cmd == VDEC_CMD_CLOSE) {
				session_destroy(s);
				send_hdr(fd, VDEC_RSP_DONE, hdr.session_id, 0, 0, 0, 0, 0);
			} else {
				/* An older vdec stayed silent here, and the guest waited for ever. */
				send_hdr(fd, VDEC_RSP_ERR, s->id, 0, 0, 0, 0, 4);
			}
		}
		free(payload);
	}
	for (int i = 0; i < MAX_SESSIONS; i++)
		if (sessions[i].active) session_destroy(&sessions[i]);
}

int main(int argc, char **argv) {
	const char *sock_path = NULL;
	for (int i = 1; i < argc; i++) {
		if (strcmp(argv[i], "--socket") == 0 && i + 1 < argc)
			sock_path = argv[++i];
		else if (argv[i][0] != '-')
			sock_path = argv[i];
	}
	if (!sock_path || strlen(sock_path) >= sizeof(((struct sockaddr_un *)0)->sun_path)) {
		fprintf(stderr, "usage: %s --socket /path/to/vdec.sock\n", argv[0]);
		return 2;
	}
	signal(SIGPIPE, SIG_IGN);
	signal(SIGINT, on_sig);
	signal(SIGTERM, on_sig);

	while (!g_stop) {
		int fd = socket(AF_UNIX, SOCK_STREAM, 0);
		if (fd < 0) { usleep(100000); continue; }
		struct sockaddr_un addr;
		memset(&addr, 0, sizeof(addr));
		addr.sun_family = AF_UNIX;
		strncpy(addr.sun_path, sock_path, sizeof(addr.sun_path) - 1);
		if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) == 0) {
			/* A frame is 3 MB at 1920x1080 and 12 MB at 3840x2160. With a Unix socket's
			 * default 8 KiB it crossed to QEMU in 8 KiB steps, each one a wakeup of both
			 * processes: most of a frame's time and of both processes' CPU. */
			int sndbuf = 0;
			for (int size = 8 << 20; size >= 256 << 10; size /= 2) {
				if (setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &size, sizeof(size)) == 0) {
					sndbuf = size;
					break;
				}
			}
			fprintf(stderr, "guesthouse-vdec: connected to %s (send buffer %d KiB)\n", sock_path,
				sndbuf >> 10);
			handle_client(fd);
			fprintf(stderr, "guesthouse-vdec: disconnected from %s\n", sock_path);
		}
		close(fd);
		if (!g_stop) usleep(100000);
	}
	return 0;
}
