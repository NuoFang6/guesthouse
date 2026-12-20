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

#include "vdec_mach.h"
#include "vdec_decode.h"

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
