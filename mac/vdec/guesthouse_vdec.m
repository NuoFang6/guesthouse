// SPDX-License-Identifier: GPL-2.0-or-later
#import <CoreFoundation/CoreFoundation.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <VideoToolbox/VideoToolbox.h>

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

#include "vdec_proto.h"

#define MAX_SESSIONS 16
#define MAX_PS_COUNT 4
#define MAX_PS_BYTES 2048
#define MAX_PAYLOAD (16u * 1024u * 1024u)

struct vdec_ps {
	uint8_t data[MAX_PS_BYTES];
	size_t len;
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
};

static volatile sig_atomic_t g_stop = 0;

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

static void dec_callback(void *decompressionOutputRefCon, void *sourceFrameRefCon,
			 OSStatus status, VTDecodeInfoFlags infoFlags,
			 CVImageBufferRef imageBuffer, CMTime pts, CMTime dur) {
	struct vdec_session *s = decompressionOutputRefCon;
	(void)sourceFrameRefCon;
	(void)infoFlags;
	(void)dur;
	if (status != noErr || !imageBuffer || s->send_err)
		return;
	CVPixelBufferRef pb = (CVPixelBufferRef)imageBuffer;
	if (CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess)
		return;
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
	bool fits = CVPixelBufferGetPlaneCount(pb) == 2 && y_src && uv_src && y_stride >= w && uv_stride >= w &&
		    CVPixelBufferGetHeightOfPlane(pb, 0) >= h && CVPixelBufferGetHeightOfPlane(pb, 1) >= uv_h;
	uint8_t *packed = fits ? malloc(total) : NULL;
	if (packed) {
		for (size_t row = 0; row < h; row++)
			memcpy(packed + row * w, y_src + row * y_stride, w);
		for (size_t row = 0; row < uv_h; row++)
			memcpy(packed + y_bytes + row * w, uv_src + row * uv_stride, w);
		uint64_t pts_val = CMTIME_IS_VALID(pts) ? (uint64_t)pts.value : 0;
		uint32_t extra = ((uint32_t)w & 0xffffu) | (((uint32_t)w & 0xffffu) << 16);
		if (!send_hdr(s->sock_fd, VDEC_RSP_FRAME, s->id, (uint32_t)total,
			      pts_val, (uint32_t)w, (uint32_t)h, extra) ||
		    !write_all(s->sock_fd, packed, total)) {
			s->send_err = 1;
		}
		free(packed);
	}
	CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
}

static void session_destroy(struct vdec_session *s) {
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
	memset(s, 0, sizeof(*s));
}

static bool ps_store(struct vdec_ps *arr, size_t *count, const uint8_t *nal, size_t len) {
	if (len > MAX_PS_BYTES) return false;
	for (size_t i = 0; i < *count; i++) {
		if (arr[i].len == len && memcmp(arr[i].data, nal, len) == 0)
			return false;
	}
	if (*count >= MAX_PS_COUNT) {
		memmove(&arr[0], &arr[1], sizeof(arr[0]) * (MAX_PS_COUNT - 1));
		*count = MAX_PS_COUNT - 1;
	}
	memcpy(arr[*count].data, nal, len);
	arr[*count].len = len;
	(*count)++;
	return true;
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
	size_t avcc_len = 0;
	size_t pos = 0, sc_len = 0;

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
				if (t == 7) { s->params_dirty |= ps_store(s->sps, &s->nsps, nal, nal_len); is_ps = true; }
				else if (t == 8) { s->params_dirty |= ps_store(s->pps, &s->npps, nal, nal_len); is_ps = true; }
				else if (t == 9) is_ps = true;
			} else {
				uint8_t t = (nal[0] >> 1) & 0x3f;
				if (t == 32) { s->params_dirty |= ps_store(s->vps, &s->nvps, nal, nal_len); is_ps = true; }
				else if (t == 33) { s->params_dirty |= ps_store(s->sps, &s->nsps, nal, nal_len); is_ps = true; }
				else if (t == 34) { s->params_dirty |= ps_store(s->pps, &s->npps, nal, nal_len); is_ps = true; }
				else if (t == 35) is_ps = true;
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
				st = VTDecompressionSessionDecodeFrame(s->dec, sb, 0, NULL, NULL);
				VTDecompressionSessionWaitForAsynchronousFrames(s->dec);
				CFRelease(sb);
			}
			CFRelease(bb);
			if (st != noErr) ok = false;
		} else {
			if (bb) CFRelease(bb);
			ok = false;
		}
	}
	free(avcc);
	return ok;
}

static void handle_client(int fd) {
	struct vdec_session sessions[MAX_SESSIONS];
	memset(sessions, 0, sizeof(sessions));
	uint32_t next_sid = 1;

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
			if (payload && hdr.payload_len > 0) {
				parse_and_decode(slot, payload, hdr.payload_len, 0, false);
				ensure_decoder(slot);
			}
			send_hdr(fd, VDEC_RSP_OK, slot->id, 0, 0, slot->width, slot->height, 0);
		} else {
			struct vdec_session *s = NULL;
			for (int i = 0; i < MAX_SESSIONS; i++) {
				if (sessions[i].active && sessions[i].id == hdr.session_id) { s = &sessions[i]; break; }
			}
			if (!s) {
				send_hdr(fd, VDEC_RSP_ERR, hdr.session_id, 0, 0, 0, 0, 2);
			} else if (hdr.cmd == VDEC_CMD_DECODE) {
				s->send_err = 0;
				bool ok = payload && hdr.payload_len > 0
					  ? parse_and_decode(s, payload, hdr.payload_len, pts, true)
					  : true;
				if (!ok || s->send_err)
					send_hdr(fd, VDEC_RSP_ERR, s->id, 0, 0, 0, 0, 3);
				else
					send_hdr(fd, VDEC_RSP_DONE, s->id, 0, 0, 0, 0, 0);
			} else if (hdr.cmd == VDEC_CMD_FLUSH) {
				if (s->dec) VTDecompressionSessionWaitForAsynchronousFrames(s->dec);
				send_hdr(fd, VDEC_RSP_DONE, s->id, 0, 0, 0, 0, 0);
			} else if (hdr.cmd == VDEC_CMD_CLOSE) {
				session_destroy(s);
				send_hdr(fd, VDEC_RSP_DONE, hdr.session_id, 0, 0, 0, 0, 0);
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
			fprintf(stderr, "guesthouse-vdec: connected to %s\n", sock_path);
			handle_client(fd);
			fprintf(stderr, "guesthouse-vdec: disconnected from %s\n", sock_path);
		}
		close(fd);
		if (!g_stop) usleep(100000);
	}
	return 0;
}
