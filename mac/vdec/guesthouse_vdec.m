// SPDX-License-Identifier: GPL-2.0-or-later
#import <CoreFoundation/CoreFoundation.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <IOSurface/IOSurface.h>
#import <VideoToolbox/VideoToolbox.h>

#include <compression.h>
#include <errno.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <poll.h>
#include <servers/bootstrap.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#ifdef VDEC_TIMING
/* Measurement build only (mac/vdec/build.sh never sets it): per frame, the decoder's time from
 * submit to output callback, the NV12 copy and the socket write, in nanoseconds, written to stderr
 * as "vdec-timing" lines when the session closes. */
#define VDEC_TIMING_MAX 8192
struct vdec_timing {
	uint64_t submit, callback, copied, written, waited;
};
#endif

#include "vdec_mach_proto.h"
#include "vdec_parameters.h"
#include "vdec_proto.h"

#define MAX_SESSIONS 16
#define MAX_PAYLOAD VDEC_MAX_AU
/* All sessions of a connection together hold at most this much (20 frames of 3840x2160). A
 * stream beyond it loses display order before the Mac loses memory. */
#define MAX_HELD_BYTES ((size_t)256 << 20)
/* Pixels the decoders of a connection may be made for together: two pictures of 8192x4320, eight
 * of 3840x2160. A decoder keeps up to 17 pictures of its size, so without this sixteen sessions
 * with the largest parameter sets would ask the Mac for more memory than it has. */
#define MAX_PICTURE_AREA ((uint64_t)2 * 8192 * 4320)
/* Lines the process may write to its log: this many at once, then one more every LOG_LINE_SECONDS.
 * A guest makes every one of them, as often as it likes (it ends the connection with one bad
 * header, and the decoder connects again), and the log is a file that nothing shortens. */
#define MAX_LOG_LINES 64
#define LOG_LINE_SECONDS 10

/* A decoded frame waiting for its turn in presentation order. */
struct vdec_held {
	uint8_t *nv12;         /* legacy raw/LZ4 mode */
	CVPixelBufferRef pb;   /* zero-copy IOSurface mode (+1 retained) */
	size_t bytes;
	uint32_t w, h;
	int64_t pts;  /* the guest's sample time, which may be negative */
};

/* A zero-copy frame currently exported to pvg-host, kept for optional
 * VDEC_CMD_READ_SURFACE CPU fallback and deterministic pool release. */
struct vdec_exported {
	uint32_t handle;
	uint32_t fourcc;
	int64_t pts;
	CVPixelBufferRef pb;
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
	uint64_t area;   /* of the picture `dec` was made for, counted in g_area; 0 without one */
	bool too_large;  /* the newest parameter sets were refused for their picture size */
	bool backpressure; /* pvg-host surface table is full; guest must FREE_SURFACE */
	int sock_fd;
	int send_err;
	/* Presentation order, stable for equal times. Nominal durations can
	 * overlap or repeat, so they cannot prove that a later B picture
	 * won't precede the next queued picture. Use the SPS reorder depth. */
	bool display_order;
	bool lz4, prefer_raw;
	bool iosurface;  /* zero-copy IOSurface Mach handoff to pvg-host */
	bool ten_bit;    /* request P010 ('x420') output for HEVC Main10 */
	uint64_t frame_count, nv12_bytes, payload_bytes;
	uint32_t reorder;
	struct h264_order order;
	struct vdec_held held[MAX_HELD];
	size_t nheld;
	struct vdec_exported exported[VDEC_MACH_MAX_SLOTS];
	int64_t last_out_pts;
	bool any_out;
	bool cur_idr;          /* the access unit being decoded is an IDR or BLA */
	uint32_t logged_reorder; /* the depth last written to the log, UINT32_MAX before the first */
	uint32_t late;
#ifdef VDEC_TIMING
	struct vdec_timing *timing;
	size_t ntiming;
#endif
};

/* One connection at a time: both are reset when a client connects. */
static size_t g_held_bytes;
static uint64_t g_area;

/* Zero-copy Mach channel to guesthouse-pvg-host (NULL unless --vdec-service is set). */
static const char *g_vdec_service;
static mach_port_t g_mach_service = MACH_PORT_NULL;
static mach_port_t g_mach_alive = MACH_PORT_NULL;
static mach_port_t g_mach_reply = MACH_PORT_NULL;
static mach_timebase_info_data_t g_tb;

static uint64_t mono_ns(void) {
	if (g_tb.denom == 0) mach_timebase_info(&g_tb);
	return mach_absolute_time() * g_tb.numer / g_tb.denom;
}

static void mach_disconnect(void) {
	if (MACH_PORT_VALID(g_mach_service)) {
		mach_port_deallocate(mach_task_self(), g_mach_service);
		g_mach_service = MACH_PORT_NULL;
	}
}

static bool mach_ensure_ports(void) {
	mach_port_t self = mach_task_self();
	if (!MACH_PORT_VALID(g_mach_reply)) {
		if (mach_port_allocate(self, MACH_PORT_RIGHT_RECEIVE, &g_mach_reply) != KERN_SUCCESS)
			return false;
	}
	if (!MACH_PORT_VALID(g_mach_alive)) {
		if (mach_port_allocate(self, MACH_PORT_RIGHT_RECEIVE, &g_mach_alive) != KERN_SUCCESS)
			return false;
		if (mach_port_insert_right(self, g_mach_alive, g_mach_alive, MACH_MSG_TYPE_MAKE_SEND) != KERN_SUCCESS) {
			mach_port_mod_refs(self, g_mach_alive, MACH_PORT_RIGHT_RECEIVE, -1);
			g_mach_alive = MACH_PORT_NULL;
			return false;
		}
	}
	return true;
}

static bool mach_connect(bool force_reconnect) {
	if (!g_vdec_service || !g_vdec_service[0]) return false;
	if (force_reconnect) mach_disconnect();
	if (MACH_PORT_VALID(g_mach_service)) return true;
	if (!mach_ensure_ports()) return false;

	mach_port_t port = MACH_PORT_NULL;
	kern_return_t kr = bootstrap_look_up(bootstrap_port, g_vdec_service, &port);
	if (kr != KERN_SUCCESS || !MACH_PORT_VALID(port)) return false;

	union {
		vdec_mach_hello_msg req;
		struct {
			vdec_mach_hello_ack_msg ack;
			mach_msg_trailer_t trailer;
		} rsp;
	} msg;
	memset(&msg, 0, sizeof(msg));
	msg.req.header.msgh_bits = MACH_MSGH_BITS_SET(MACH_MSG_TYPE_COPY_SEND, MACH_MSG_TYPE_MAKE_SEND_ONCE, 0,
						      MACH_MSGH_BITS_COMPLEX);
	msg.req.header.msgh_size = sizeof(msg.req);
	msg.req.header.msgh_remote_port = port;
	msg.req.header.msgh_local_port = g_mach_reply;
	msg.req.header.msgh_id = VDEC_MACH_MSG_HELLO;
	msg.req.body.msgh_descriptor_count = 1;
	msg.req.alive_port.name = g_mach_alive;
	msg.req.alive_port.disposition = MACH_MSG_TYPE_COPY_SEND;
	msg.req.alive_port.type = MACH_MSG_PORT_DESCRIPTOR;
	msg.req.version = VDEC_MACH_VERSION;
	msg.req.flags = 0;

	kr = mach_msg(&msg.req.header, MACH_SEND_MSG | MACH_RCV_MSG | MACH_SEND_TIMEOUT | MACH_RCV_TIMEOUT,
		      sizeof(msg.req), sizeof(msg.rsp), g_mach_reply, VDEC_MACH_TIMEOUT_MS, MACH_PORT_NULL);
	if (kr != MACH_MSG_SUCCESS || msg.rsp.ack.header.msgh_id != VDEC_MACH_MSG_HELLO_ACK ||
	    msg.rsp.ack.header.msgh_size < sizeof(vdec_mach_hello_ack_msg) ||
	    msg.rsp.ack.status != VDEC_MACH_STATUS_OK) {
		mach_port_deallocate(mach_task_self(), port);
		return false;
	}
	g_mach_service = port;
	return true;
}

static bool mach_import_surface(uint32_t session_id, uint64_t frame_id, int64_t pts,
				uint32_t w, uint32_t h, uint32_t fourcc, IOSurfaceRef surf,
				vdec_mach_import_ack_msg *ack_out) {
	for (int attempt = 0; attempt < 2; attempt++) {
		if (!mach_connect(attempt > 0)) return false;
		mach_port_t surf_port = IOSurfaceCreateMachPort(surf);
		if (!MACH_PORT_VALID(surf_port)) return false;

		union {
			vdec_mach_import_msg req;
			struct {
				vdec_mach_import_ack_msg ack;
				mach_msg_trailer_t trailer;
			} rsp;
		} msg;
		memset(&msg, 0, sizeof(msg));
		msg.req.header.msgh_bits = MACH_MSGH_BITS_SET(MACH_MSG_TYPE_COPY_SEND, MACH_MSG_TYPE_MAKE_SEND_ONCE,
							      0, MACH_MSGH_BITS_COMPLEX);
		msg.req.header.msgh_size = sizeof(msg.req);
		msg.req.header.msgh_remote_port = g_mach_service;
		msg.req.header.msgh_local_port = g_mach_reply;
		msg.req.header.msgh_id = VDEC_MACH_MSG_IMPORT;
		msg.req.body.msgh_descriptor_count = 1;
		msg.req.surface.name = surf_port;
		msg.req.surface.disposition = MACH_MSG_TYPE_MOVE_SEND;
		msg.req.surface.type = MACH_MSG_PORT_DESCRIPTOR;
		msg.req.version = VDEC_MACH_VERSION;
		msg.req.session_id = session_id;
		msg.req.width = w;
		msg.req.height = h;
		msg.req.fourcc = fourcc;
		msg.req.flags = 0;
		msg.req.frame_id = frame_id;
		msg.req.pts = (uint64_t)pts;
		msg.req.send_ts_ns = mono_ns();

		kern_return_t kr = mach_msg(&msg.req.header,
					    MACH_SEND_MSG | MACH_RCV_MSG | MACH_SEND_TIMEOUT | MACH_RCV_TIMEOUT,
					    sizeof(msg.req), sizeof(msg.rsp), g_mach_reply, VDEC_MACH_TIMEOUT_MS,
					    MACH_PORT_NULL);
		if (kr == MACH_SEND_TIMED_OUT || kr == MACH_SEND_INTERRUPTED) {
			mach_msg_destroy(&msg.req.header);
			return false;
		}
		if ((kr & MACH_MSG_MASK) == MACH_SEND_INVALID_DEST) {
			mach_port_deallocate(mach_task_self(), surf_port);
			mach_disconnect();
			continue;
		}
		if (kr != MACH_MSG_SUCCESS) {
			if (kr < MACH_RCV_IN_PROGRESS)
				mach_port_deallocate(mach_task_self(), surf_port);
			return false;
		}
		if (msg.rsp.ack.header.msgh_id != VDEC_MACH_MSG_IMPORT_ACK ||
		    msg.rsp.ack.header.msgh_size < sizeof(vdec_mach_import_ack_msg))
			return false;
		*ack_out = msg.rsp.ack;
		return true;
	}
	return false;
}

static bool mach_release_surface(uint32_t session_id, uint32_t handle) {
	if (!MACH_PORT_VALID(g_mach_service) || !handle) return false;
	union {
		vdec_mach_release_msg req;
		struct {
			vdec_mach_release_ack_msg ack;
			mach_msg_trailer_t trailer;
		} rsp;
	} msg;
	memset(&msg, 0, sizeof(msg));
	msg.req.header.msgh_bits = MACH_MSGH_BITS_SET(MACH_MSG_TYPE_COPY_SEND, MACH_MSG_TYPE_MAKE_SEND_ONCE, 0, 0);
	msg.req.header.msgh_size = sizeof(msg.req);
	msg.req.header.msgh_remote_port = g_mach_service;
	msg.req.header.msgh_local_port = g_mach_reply;
	msg.req.header.msgh_id = VDEC_MACH_MSG_RELEASE;
	msg.req.version = VDEC_MACH_VERSION;
	msg.req.session_id = session_id;
	msg.req.surface_handle = handle;
	kern_return_t kr = mach_msg(&msg.req.header,
				    MACH_SEND_MSG | MACH_RCV_MSG | MACH_SEND_TIMEOUT | MACH_RCV_TIMEOUT,
				    sizeof(msg.req), sizeof(msg.rsp), g_mach_reply, VDEC_MACH_TIMEOUT_MS,
				    MACH_PORT_NULL);
	if (kr == MACH_SEND_INVALID_DEST) mach_disconnect();
	return kr == MACH_MSG_SUCCESS && msg.rsp.ack.header.msgh_id == VDEC_MACH_MSG_RELEASE_ACK;
}

static void mach_close_session(uint32_t session_id) {
	if (!MACH_PORT_VALID(g_mach_service)) return;
	union {
		vdec_mach_close_msg req;
		struct {
			vdec_mach_close_ack_msg ack;
			mach_msg_trailer_t trailer;
		} rsp;
	} msg;
	memset(&msg, 0, sizeof(msg));
	msg.req.header.msgh_bits = MACH_MSGH_BITS_SET(MACH_MSG_TYPE_COPY_SEND, MACH_MSG_TYPE_MAKE_SEND_ONCE, 0, 0);
	msg.req.header.msgh_size = sizeof(msg.req);
	msg.req.header.msgh_remote_port = g_mach_service;
	msg.req.header.msgh_local_port = g_mach_reply;
	msg.req.header.msgh_id = VDEC_MACH_MSG_CLOSE_SESSION;
	msg.req.version = VDEC_MACH_VERSION;
	msg.req.session_id = session_id;
	kern_return_t kr = mach_msg(&msg.req.header,
				    MACH_SEND_MSG | MACH_RCV_MSG | MACH_SEND_TIMEOUT | MACH_RCV_TIMEOUT,
				    sizeof(msg.req), sizeof(msg.rsp), g_mach_reply, VDEC_MACH_TIMEOUT_MS,
				    MACH_PORT_NULL);
	if (kr == MACH_SEND_INVALID_DEST) mach_disconnect();
}

static void exported_drop_handle(struct vdec_session *s, uint32_t handle) {
	if (!handle) return;
	for (size_t i = 0; i < VDEC_MACH_MAX_SLOTS; i++) {
		if (s->exported[i].pb && s->exported[i].handle == handle) {
			CVPixelBufferRelease(s->exported[i].pb);
			memset(&s->exported[i], 0, sizeof(s->exported[i]));
		}
	}
}

static void exported_store(struct vdec_session *s, uint32_t handle, uint32_t fourcc,
			   int64_t pts, CVPixelBufferRef pb) {
	exported_drop_handle(s, handle);
	size_t slot = VDEC_MACH_MAX_SLOTS;
	for (size_t i = 0; i < VDEC_MACH_MAX_SLOTS; i++) {
		if (!s->exported[i].pb) { slot = i; break; }
	}
	if (slot == VDEC_MACH_MAX_SLOTS) {
		slot = 0;
		CVPixelBufferRelease(s->exported[0].pb);
	}
	s->exported[slot] = (struct vdec_exported){
		.handle = handle,
		.fourcc = fourcc,
		.pts = pts,
		.pb = CVPixelBufferRetain(pb),
	};
}

static void exported_drop_all(struct vdec_session *s) {
	for (size_t i = 0; i < VDEC_MACH_MAX_SLOTS; i++) {
		if (s->exported[i].pb) {
			CVPixelBufferRelease(s->exported[i].pb);
			memset(&s->exported[i], 0, sizeof(s->exported[i]));
		}
	}
}

static uint32_t pb_fourcc(CVPixelBufferRef pb) {
	OSType fmt = CVPixelBufferGetPixelFormatType(pb);
	if (fmt == kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange ||
	    fmt == kCVPixelFormatType_420YpCbCr10BiPlanarFullRange)
		return VDEC_FOURCC_P010;
	return VDEC_FOURCC_NV12;
}

/* The decoder waits in read() for the guest's next message, in write() for QEMU to take a frame,
 * or inside VideoToolbox, and none of them returns for a signal: a flag set here was only seen
 * once the guest sent something more. Nothing needs to be put in order before the end. */
static void on_sig(int sig) {
	(void)sig;
	_exit(0);
}

/* Whether one more line may go to the log (see MAX_LOG_LINES). */
static bool log_line(void) {
	static unsigned left = MAX_LOG_LINES;
	static time_t since;
	struct timespec now;
	clock_gettime(CLOCK_MONOTONIC, &now);
	if (left < MAX_LOG_LINES && now.tv_sec - since >= LOG_LINE_SECONDS) {
		time_t more = (now.tv_sec - since) / LOG_LINE_SECONDS;
		left = more > MAX_LOG_LINES - left ? MAX_LOG_LINES : left + (unsigned)more;
		since += more * LOG_LINE_SECONDS;
	}
	if (left == 0) return false;
	if (left == MAX_LOG_LINES) since = now.tv_sec;
	left--;
	return true;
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

/* Packs a bi-planar pixel buffer (NV12 1 byte/sample or P010 2 bytes/sample) with strides dropped. */
static uint8_t *frame_pack_planar(CVPixelBufferRef pb, size_t *w_out, size_t *h_out, size_t *bytes_out,
				  size_t *row_bytes_out) {
	if (CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess)
		return NULL;
	size_t w = CVPixelBufferGetWidth(pb);
	size_t h = CVPixelBufferGetHeight(pb);
	size_t uv_h = (h + 1) / 2;
	size_t bpc = pb_fourcc(pb) == VDEC_FOURCC_P010 ? 2 : 1;
	size_t row_bytes = w * bpc;
	size_t y_bytes = row_bytes * h;
	size_t uv_bytes = row_bytes * uv_h;
	size_t total = y_bytes + uv_bytes;
	const uint8_t *y_src = CVPixelBufferGetBaseAddressOfPlane(pb, 0);
	size_t y_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0);
	const uint8_t *uv_src = CVPixelBufferGetBaseAddressOfPlane(pb, 1);
	size_t uv_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 1);
	bool fits = w && h && w <= VDEC_MAX_SIDE && h <= VDEC_MAX_SIDE &&
		    CVPixelBufferGetPlaneCount(pb) == 2 && y_src && uv_src && y_stride >= row_bytes &&
		    uv_stride >= row_bytes && CVPixelBufferGetHeightOfPlane(pb, 0) >= h &&
		    CVPixelBufferGetHeightOfPlane(pb, 1) >= uv_h;
	uint8_t *packed = fits ? malloc(total) : NULL;
	if (packed) {
		for (size_t row = 0; row < h; row++)
			memcpy(packed + row * row_bytes, y_src + row * y_stride, row_bytes);
		for (size_t row = 0; row < uv_h; row++)
			memcpy(packed + y_bytes + row * row_bytes, uv_src + row * uv_stride, row_bytes);
	}
	CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
	*w_out = w;
	*h_out = h;
	*bytes_out = total;
	if (row_bytes_out) *row_bytes_out = row_bytes;
	return packed;
}

/* The frame as packed NV12 (strides dropped), as the guest takes it; NULL if it cannot be read. */
static uint8_t *frame_pack(CVPixelBufferRef pb, size_t *w_out, size_t *h_out, size_t *bytes_out) {
	return frame_pack_planar(pb, w_out, h_out, bytes_out, NULL);
}

/* Zero-copy output: transfers the hardware IOSurface via Mach port to pvg-host and sends only the
 * 64-byte vdec_surface_meta reply over vdec.sock (0 bytes of raw YUV cross QEMU or guest RAM). */
static void frame_emit_iosurface(struct vdec_session *s, int64_t pts, CVPixelBufferRef pb) {
	if (s->send_err) return;
	IOSurfaceRef surf = CVPixelBufferGetIOSurface(pb);
	if (!surf) { s->send_err = 1; return; }
	size_t w = CVPixelBufferGetWidth(pb);
	size_t h = CVPixelBufferGetHeight(pb);
	uint32_t fourcc = pb_fourcc(pb);
	uint64_t fid = ++s->frame_count;

	vdec_mach_import_ack_msg ack;
	memset(&ack, 0, sizeof(ack));
	if (!mach_import_surface(s->id, fid, pts, (uint32_t)w, (uint32_t)h, fourcc, surf, &ack)) {
		s->send_err = 1;
		return;
	}
	if (ack.status == VDEC_MACH_STATUS_FULL) {
		s->backpressure = true;
		s->send_err = 1;
		return;
	}
	if (ack.status != VDEC_MACH_STATUS_OK || !ack.surface_handle) {
		s->send_err = 1;
		return;
	}
	if (ack.evicted_handle) exported_drop_handle(s, ack.evicted_handle);
	exported_store(s, ack.surface_handle, fourcc, pts, pb);

	struct vdec_surface_meta meta = {
		.frame_id = fid,
		.pts = (uint64_t)pts,
		.surface_handle = ack.surface_handle,
		.width = (uint32_t)w,
		.height = (uint32_t)h,
		.fourcc = fourcc,
		.status = 0,
		.flags = (fourcc == VDEC_FOURCC_P010 ? 2u : 0u),
		.y_stride = ack.y_stride,
		.uv_stride = ack.uv_stride,
		.crop_w = (uint32_t)w,
		.crop_h = (uint32_t)h,
		.iosurface_id = ack.iosurface_id,
		.reserved = 0,
	};
	s->payload_bytes += sizeof(meta);
	if (!send_hdr(s->sock_fd, VDEC_RSP_SURFACE, s->id, (uint32_t)sizeof(meta), (uint64_t)pts,
		      (uint32_t)w, (uint32_t)h, ack.surface_handle) ||
	    !write_all(s->sock_fd, &meta, sizeof(meta))) {
		s->send_err = 1;
	}
#ifdef VDEC_TIMING
	size_t slot = s->display_order && s->ntiming > 0 ? s->ntiming - 1 : s->ntiming;
	if (s->timing && slot < VDEC_TIMING_MAX) s->timing[slot].written = mach_absolute_time();
#endif
	s->last_out_pts = pts;
	s->any_out = true;
}

static void frame_write(struct vdec_session *s, int64_t pts, size_t w, size_t h,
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
	s->any_out = true;
}

/* Writes the earliest held frames until at most `keep` wait. */
static void held_emit(struct vdec_session *s, size_t keep) {
	while (s->nheld > keep) {
		struct vdec_held f = s->held[0];
		s->nheld--;
		g_held_bytes -= f.bytes;
		memmove(&s->held[0], &s->held[1], sizeof(s->held[0]) * s->nheld);
		if (f.pb) {
			frame_emit_iosurface(s, f.pts, f.pb);
			CVPixelBufferRelease(f.pb);
		} else {
			frame_write(s, f.pts, f.w, f.h, f.nv12, f.bytes);
			free(f.nv12);
		}
	}
}

static void held_drop(struct vdec_session *s) {
	for (size_t i = 0; i < s->nheld; i++) {
		g_held_bytes -= s->held[i].bytes;
		if (s->held[i].pb)
			CVPixelBufferRelease(s->held[i].pb);
		else
			free(s->held[i].nv12);
	}
	s->nheld = 0;
	s->any_out = false;
	s->late = 0;
}

/* Keeps held[] sorted by presentation time, decode order among equal times. Takes nv12 or pb. */
static void held_insert(struct vdec_session *s, uint8_t *nv12, CVPixelBufferRef pb,
			size_t bytes, size_t w, size_t h, int64_t pts) {
	if (s->any_out && pts < s->last_out_pts && s->cur_idr) {
		/* Time starts again at an IDR or BLA (a loop, a splice): everything before it has
		 * left already, so nothing is late. */
		s->any_out = false;
	} else if (s->any_out && pts < s->last_out_pts) {
		/* The stream reorders deeper than its parameter sets said: this frame leaves late,
		 * and the next ones wait one frame longer. */
		if (s->late++ == 0 && log_line()) {
			fprintf(stderr, "guesthouse-vdec: session %u: a frame came after its turn\n", s->id);
		}
		if (s->reorder < MAX_HELD - 1) s->reorder++;
	}
	if (s->nheld == MAX_HELD) held_emit(s, MAX_HELD - 1);
	size_t i = s->nheld;
	while (i > 0 && s->held[i - 1].pts > pts) i--;
	memmove(&s->held[i + 1], &s->held[i], sizeof(s->held[0]) * (s->nheld - i));
	s->held[i] = (struct vdec_held){ .nv12 = nv12, .pb = pb, .bytes = bytes, .w = (uint32_t)w, .h = (uint32_t)h,
					 .pts = pts };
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
	int64_t pts_val = CMTIME_IS_VALID(pts) ? pts.value : 0;
	if (s->iosurface) {
		CVPixelBufferRef pb = (CVPixelBufferRef)imageBuffer;
		size_t w = CVPixelBufferGetWidth(pb);
		size_t h = CVPixelBufferGetHeight(pb);
		if (!w || !h || w > VDEC_MAX_SIDE || h > VDEC_MAX_SIDE || !CVPixelBufferGetIOSurface(pb)) {
			s->send_err = 1;
			return;
		}
#ifdef VDEC_TIMING
		if (tm) tm->copied = mach_absolute_time();
#endif
		if (s->display_order) {
			size_t bpc = pb_fourcc(pb) == VDEC_FOURCC_P010 ? 2 : 1;
			size_t est = w * bpc * (h + (h + 1) / 2);
			held_insert(s, NULL, CVPixelBufferRetain(pb), est, w, h, pts_val);
			return;
		}
		frame_emit_iosurface(s, pts_val, pb);
		return;
	}
	size_t w = 0, h = 0, total = 0;
	uint8_t *packed = frame_pack((CVPixelBufferRef)imageBuffer, &w, &h, &total);
	if (!packed) { s->send_err = 1; return; }
#ifdef VDEC_TIMING
	if (tm) tm->copied = mach_absolute_time();
#endif
	if (s->display_order) {
		held_insert(s, packed, NULL, total, w, h, pts_val);
		return;
	}
	frame_write(s, pts_val, w, h, packed, total);
	free(packed);
}

static void session_destroy(struct vdec_session *s) {
	if (s->lz4 && s->frame_count && log_line()) {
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
	g_area -= s->area;
	held_drop(s);
	exported_drop_all(s);
	if (s->iosurface) mach_close_session(s->id);
	memset(s, 0, sizeof(*s));
}

/* The depth of the newest SPS; the deepest any stream may need if it cannot be read. */
static void session_reorder(struct vdec_session *s) {
	if (!s->nsps) return;
	const struct vdec_ps *sps = &s->sps[s->nsps - 1];
	int n = s->codec == VDEC_CODEC_H264 ? sps_reorder_h264(sps->data, sps->len, &s->order)
					    : sps_reorder_hevc(sps->data, sps->len);
	uint32_t want = n < 0 ? MAX_HELD - 1 : (uint32_t)n;
	if (want != s->logged_reorder && log_line()) {
		s->logged_reorder = want;
		fprintf(stderr, "guesthouse-vdec: session %u: %s, frames wait for %u later one(s)%s\n", s->id,
			s->codec == VDEC_CODEC_H264 ? "H.264" : "HEVC", want, n < 0 ? " (SPS not read)" : "");
	}
	s->reorder = want;
}

static bool ensure_decoder(struct vdec_session *s) {
	if (s->dec && !s->params_dirty) return true;
	s->too_large = false;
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
	/* The picture size is the guest's word (its parameter sets). A decoder is made only for one
	 * that a frame may have (frame_pack takes no larger one), and only while all decoders of the
	 * connection stay within MAX_PICTURE_AREA; the decoder there was stays as it is. */
	CMVideoDimensions dim = CMVideoFormatDescriptionGetDimensions(fmt);
	uint64_t area = dim.width > 0 && dim.height > 0 ? (uint64_t)dim.width * (uint64_t)dim.height : 0;
	s->too_large = !area || (uint32_t)dim.width > VDEC_MAX_SIDE || (uint32_t)dim.height > VDEC_MAX_SIDE ||
		       g_area - s->area + area > MAX_PICTURE_AREA;
	if (s->too_large) {
		CFRelease(fmt);
		return false;
	}
	if (s->display_order) session_reorder(s);

	if (s->dec) {
		if (VTDecompressionSessionCanAcceptFormatDescription(s->dec, fmt)) {
			if (s->fmt) CFRelease(s->fmt);
			s->fmt = fmt;
			s->params_dirty = false;
			g_area += area - s->area;
			s->area = area;
			return true;
		}
		VTDecompressionSessionWaitForAsynchronousFrames(s->dec);
		VTDecompressionSessionInvalidate(s->dec);
		CFRelease(s->dec);
		s->dec = NULL;
	}
	g_area -= s->area;
	s->area = 0;
	if (s->fmt) CFRelease(s->fmt);
	s->fmt = fmt;

	NSDictionary *spec = @{
		(__bridge NSString *)kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder : @YES,
	};
	OSType pix_fmt = (s->iosurface && s->ten_bit)
		? kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
		: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
	NSDictionary *attrs = s->iosurface ? @{
		(__bridge NSString *)kCVPixelBufferPixelFormatTypeKey : @(pix_fmt),
		(__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{},
		(__bridge NSString *)kCVPixelBufferMetalCompatibilityKey : @YES,
	} : @{
		(__bridge NSString *)kCVPixelBufferPixelFormatTypeKey : @(pix_fmt),
		(__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{},
	};
	VTDecompressionOutputCallbackRecord cb = { .decompressionOutputCallback = dec_callback, .decompressionOutputRefCon = s };
	st = VTDecompressionSessionCreate(kCFAllocatorDefault, s->fmt,
					  (__bridge CFDictionaryRef)spec,
					  (__bridge CFDictionaryRef)attrs,
					  &cb, &s->dec);
	s->params_dirty = false;
	if (st == noErr && s->dec && s->display_order && log_line()) {
		CFTypeRef hardware = NULL;
		VTSessionCopyProperty(s->dec, kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder,
				      kCFAllocatorDefault, &hardware);
		fprintf(stderr, "guesthouse-vdec: session %u: hardware %s\n", s->id,
			hardware == kCFBooleanTrue ? "yes" : hardware == kCFBooleanFalse ? "no" : "unknown");
		if (hardware) CFRelease(hardware);
	}
	if (st != noErr || !s->dec) return false;
	s->area = area;
	g_area += area;
	return true;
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

/* With no declared depth, a progressive stream can still prove that there
 * is no gap for a B picture. Follow consecutive picture order counts from
 * IDR, never sample durations or the number of reference frames. A gap
 * (including encoders counting by twos) restores the full DPB until IDR. */
static bool h264_consecutive(struct vdec_session *s, const uint8_t *slice, size_t len, bool idr) {
	struct h264_order *o = &s->order;
	if (!o->poc_bits || s->nsps != 1 || s->npps != 1 || !slice || (!idr && !o->consecutive))
		return false;
	struct rbsp r;
	rbsp_init(&r, s->pps->data + 1, s->pps->len - 1);
	uint32_t pps = rb_ue(&r), sps = rb_ue(&r);
	rb_u(&r, 1);
	if (rb_u(&r, 1) || r.bad || sps != (uint32_t)s->sps->id) return false; /* bottom field offset */
	rbsp_init(&r, slice + 1, len > 33 ? 32 : len - 1);
	if (rb_ue(&r) != 0) return false;
	uint32_t type = rb_ue(&r);
	if (type > 9 || type % 5 != (idr ? 2u : 0u) || rb_ue(&r) != pps) return false;
	rb_u(&r, o->frame_bits);
	if (idr) rb_ue(&r);
	uint32_t poc = rb_u(&r, o->poc_bits);
	if (r.bad || poc != (idr ? 0 : o->next_poc)) return false;
	o->next_poc = (poc + 1) & ((1u << o->poc_bits) - 1);
	return true;
}

static bool parse_and_decode(struct vdec_session *s, const uint8_t *buf, size_t len, uint64_t pts, bool decode_vcl) {
	/* A unit behind a 3-byte start code grows by one byte (its 4-byte length), and every unit
	 * takes at least 4 bytes of the input, so the AVCC copy is at most len + len / 4. */
	uint8_t *avcc = decode_vcl ? malloc(len + len / 4 + 4) : NULL;
	if (decode_vcl && !avcc) return false;
	size_t avcc_len = 0;
	size_t pos = 0, sc_len = 0;
	bool idr = false, no_leading = false;
	const uint8_t *slice = NULL;
	size_t slice_len = 0;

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
				if (!slice && (t == 1 || t == 5)) {
					slice = nal;
					slice_len = nal_len;
				}
				if (t == 7) { s->params_dirty |= ps_store(s->sps, &s->nsps, nal, nal_len, ps_id(s->codec, t, nal, nal_len)); is_ps = true; }
				else if (t == 8) { s->params_dirty |= ps_store(s->pps, &s->npps, nal, nal_len, ps_id(s->codec, t, nal, nal_len)); is_ps = true; }
				else if (t == 9) is_ps = true;
				else if (t == 5) idr = no_leading = true;
			} else {
				uint8_t t = (nal[0] >> 1) & 0x3f;
				if (t == 32) { s->params_dirty |= ps_store(s->vps, &s->nvps, nal, nal_len, ps_id(s->codec, t, nal, nal_len)); is_ps = true; }
				else if (t == 33) { s->params_dirty |= ps_store(s->sps, &s->nsps, nal, nal_len, ps_id(s->codec, t, nal, nal_len)); is_ps = true; }
				else if (t == 34) { s->params_dirty |= ps_store(s->pps, &s->npps, nal, nal_len, ps_id(s->codec, t, nal, nal_len)); is_ps = true; }
				else if (t == 35) is_ps = true;
				else if (t >= 16 && t <= 20) {
					idr = true;
					no_leading = t == 18 || t == 20; /* BLA_N_LP, IDR_N_LP */
				}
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
		/* In continuous playback an IDR without leading pictures can
		 * stay behind the queued frames. Emptying the queue here would
		 * stall one DECODE on several full serial transfers every GOP. */
		bool continuous = no_leading && !s->params_dirty && s->nheld &&
				  s->held[s->nheld - 1].pts <= (int64_t)pts;
		if (!ensure_decoder(s)) {
			free(avcc);
			return false;
		}
		/* Every frame decoded before an IDR or BLA is shown before it. */
		if (s->display_order && idr && !continuous) held_emit(s, 0);
		s->cur_idr = idr;
		s->order.consecutive = s->display_order && !s->nheld && s->codec == VDEC_CODEC_H264 &&
				       h264_consecutive(s, slice, slice_len, idr);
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
				/* With neither asynchronous nor temporal processing enabled,
				 * VideoToolbox completes the callback before returning. */
				st = VTDecompressionSessionDecodeFrame(s->dec, sb, 0, NULL, NULL);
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
		/* H.264 IDRs and HEVC random access pictures without leading
		 * pictures are first in display order. Don't wait for the DPB
		 * to fill before a player can paint a seek preview. */
		if (s->display_order) {
			bool immediate = (no_leading && !continuous) || (s->order.consecutive && !s->late);
			held_emit(s, immediate ? 0 : s->reorder);
		}
	}
	free(avcc);
	return ok;
}

static void handle_client(int fd) {
	struct vdec_session sessions[MAX_SESSIONS];
	memset(sessions, 0, sizeof(sessions));
	uint32_t next_sid = 1;
	g_held_bytes = 0;
	g_area = 0;

	for (;;) {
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
			if (hdr.payload_len > VDEC_MAX_HEADER) {
				send_hdr(fd, VDEC_RSP_ERR, 0, 0, 0, 0, 0, VDEC_ERR_TOO_LARGE);
				free(payload);
				continue;
			}
			/* The guest's port has one owner at a time, and one that went away without CLOSE
			 * (a program that was ended) left its sessions here: the next owner says so. */
			bool reset = (hdr.session_id & VDEC_OPEN_RESET) != 0;
			for (int i = 0; reset && i < MAX_SESSIONS; i++)
				if (sessions[i].active) session_destroy(&sessions[i]);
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
			if ((hdr.session_id & VDEC_OPEN_IOSURFACE) != 0 && mach_connect(false)) {
				slot->iosurface = true;
				slot->lz4 = false; /* zero-copy IOSurface mode never sends raw/LZ4 frames */
				if ((hdr.session_id & VDEC_OPEN_10BIT) != 0 && slot->codec == VDEC_CODEC_HEVC)
					slot->ten_bit = true;
			}
			slot->logged_reorder = UINT32_MAX;
			if (payload && hdr.payload_len > 0) {
				parse_and_decode(slot, payload, hdr.payload_len, 0, false);
				ensure_decoder(slot);
			}
			uint32_t granted = (slot->display_order ? VDEC_FEAT_DISPLAY_ORDER : 0) |
					   (slot->lz4 ? VDEC_FEAT_LZ4 : 0) |
					   (reset ? VDEC_FEAT_RESET : 0) |
					   (slot->iosurface ? VDEC_FEAT_IOSURFACE : 0) |
					   (slot->ten_bit ? VDEC_FEAT_10BIT : 0);
			send_hdr(fd, VDEC_RSP_OK, slot->id, 0, reset ? pts : 0, slot->width, slot->height, granted);
		} else {
			struct vdec_session *s = NULL;
			for (int i = 0; i < MAX_SESSIONS; i++) {
				if (sessions[i].active && sessions[i].id == hdr.session_id) { s = &sessions[i]; break; }
			}
			if (!s) {
				send_hdr(fd, VDEC_RSP_ERR, hdr.session_id, 0, 0, 0, 0, 2);
			} else if (hdr.cmd == VDEC_CMD_DECODE) {
				s->send_err = 0;
				s->backpressure = false;
				s->prefer_raw = (hdr.w & VDEC_DECODE_RAW) != 0;
				bool ok = payload && hdr.payload_len > 0
					  ? parse_and_decode(s, payload, hdr.payload_len, pts, true)
					  : true;
				if (!ok || s->send_err) {
					uint32_t code = s->backpressure ? VDEC_ERR_BACKPRESSURE
							: (!ok && s->too_large ? VDEC_ERR_TOO_LARGE : 3);
					send_hdr(fd, VDEC_RSP_ERR, s->id, 0, 0, 0, 0, code);
				} else {
					send_hdr(fd, VDEC_RSP_DONE, s->id, 0, 0, 0, 0, 0);
				}
			} else if (hdr.cmd == VDEC_CMD_DRAIN && s->display_order) {
				s->send_err = 0;
				s->backpressure = false;
				if (s->dec) VTDecompressionSessionWaitForAsynchronousFrames(s->dec);
				held_emit(s, 0);
				s->any_out = false; /* what comes next may start anywhere (a seek) */
				s->late = 0;
				s->order.consecutive = false;
				if (s->send_err)
					send_hdr(fd, VDEC_RSP_ERR, s->id, 0, 0, 0, 0,
						 s->backpressure ? VDEC_ERR_BACKPRESSURE : 3);
				else
					send_hdr(fd, VDEC_RSP_DONE, s->id, 0, 0, 0, 0, 0);
			} else if (hdr.cmd == VDEC_CMD_FLUSH) {
				/* A seek: frames still held are dropped, as an MFT drops its output. */
				if (s->dec) VTDecompressionSessionWaitForAsynchronousFrames(s->dec);
				held_drop(s);
				s->order.consecutive = false;
				send_hdr(fd, VDEC_RSP_DONE, s->id, 0, 0, 0, 0, 0);
			} else if (hdr.cmd == VDEC_CMD_FREE_SURFACE && s->iosurface) {
				uint32_t handle = hdr.extra;
				exported_drop_handle(s, handle);
				mach_release_surface(s->id, handle);
				send_hdr(fd, VDEC_RSP_DONE, s->id, 0, 0, 0, 0, handle);
			} else if (hdr.cmd == VDEC_CMD_READ_SURFACE && s->iosurface) {
				uint32_t handle = hdr.extra;
				struct vdec_exported *found = NULL;
				for (size_t i = 0; i < VDEC_MACH_MAX_SLOTS; i++) {
					if (s->exported[i].pb && s->exported[i].handle == handle) {
						found = &s->exported[i];
						break;
					}
				}
				if (!found) {
					send_hdr(fd, VDEC_RSP_ERR, s->id, 0, 0, 0, 0, 2);
				} else {
					size_t pw = 0, ph = 0, pbytes = 0, rbytes = 0;
					uint8_t *packed = frame_pack_planar(found->pb, &pw, &ph, &pbytes, &rbytes);
					if (!packed) {
						send_hdr(fd, VDEC_RSP_ERR, s->id, 0, 0, 0, 0, 3);
					} else {
						uint32_t extra = ((uint32_t)rbytes & 0xffffu) |
								 (((uint32_t)rbytes & 0xffffu) << 16);
						bool ok = send_hdr(fd, VDEC_RSP_FRAME, s->id, (uint32_t)pbytes,
								   (uint64_t)found->pts, (uint32_t)pw, (uint32_t)ph,
								   extra) &&
							  write_all(fd, packed, pbytes);
						free(packed);
						send_hdr(fd, ok ? VDEC_RSP_DONE : VDEC_RSP_ERR, s->id, 0, 0, 0, 0,
							 ok ? 0 : 3);
					}
				}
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
		else if (strcmp(argv[i], "--vdec-service") == 0 && i + 1 < argc)
			g_vdec_service = argv[++i];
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

	for (;;) {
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
			if (log_line())
				fprintf(stderr, "guesthouse-vdec: connected to %s (send buffer %d KiB)\n", sock_path,
					sndbuf >> 10);
			handle_client(fd);
			if (log_line()) fprintf(stderr, "guesthouse-vdec: disconnected from %s\n", sock_path);
		}
		close(fd);
		usleep(100000);
	}
}
