/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#import <CoreMedia/CoreMedia.h>
#import <VideoToolbox/VideoToolbox.h>
#include <mach/mach.h>
#include <servers/bootstrap.h>
#include "vdec_mach_proto.h"

static OSStatus fake_create(CFAllocatorRef, CMVideoFormatDescriptionRef, CFDictionaryRef, CFDictionaryRef,
			    const VTDecompressionOutputCallbackRecord *, VTDecompressionSessionRef *);
static OSStatus fake_decode(VTDecompressionSessionRef, CMSampleBufferRef, VTDecodeFrameFlags, void *,
			    VTDecodeInfoFlags *);
static OSStatus fake_wait(VTDecompressionSessionRef);
static kern_return_t fake_look_up(mach_port_t, const char *, mach_port_t *);
static mach_msg_return_t fake_msg(mach_msg_header_t *, mach_msg_option_t, mach_msg_size_t, mach_msg_size_t,
				  mach_port_name_t, mach_msg_timeout_t, mach_port_name_t);
#define VTDecompressionSessionCreate fake_create
#define VTDecompressionSessionDecodeFrame fake_decode
#define VTDecompressionSessionWaitForAsynchronousFrames fake_wait
#define bootstrap_look_up fake_look_up
#define mach_msg fake_msg
#define main guesthouse_vdec_main
#include "guesthouse_vdec.m"
#undef main
#undef VTDecompressionSessionCreate

#define CHECK(x) do { if (!(x)) { fprintf(stderr, "%s: line %d: %s\n", g_name, __LINE__, #x); exit(1); } } while (0)
static const char *g_name;

/* VideoToolbox: four units go in, then all four end, the last one first and the first one last. */
enum how { FINE, BAD, REFUSED, DROPPED, LOST, WRONG_DEPTH };
struct unit { void *ref; CMTime pts; int n; };
static VTDecompressionOutputCallbackRecord g_cb;
static struct unit g_inside[MAX_ASYNC_INFLIGHT];
static int g_ninside, g_taken, g_waits;
static enum how g_how[128];
static int64_t g_pts[128];

static void end_unit(struct unit u) {
	CVPixelBufferRef pb = NULL;
	if (g_how[u.n] == LOST) return;
	if (g_how[u.n] == FINE || g_how[u.n] == WRONG_DEPTH) {
		OSType fmt = g_how[u.n] == WRONG_DEPTH ? kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
						      : kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
		NSDictionary *attrs = @{ (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{} };
		CHECK(CVPixelBufferCreate(NULL, 64 + 2 * (size_t)u.n, 64, fmt,
					  (__bridge CFDictionaryRef)attrs, &pb) == kCVReturnSuccess);
	}
	g_cb.decompressionOutputCallback(g_cb.decompressionOutputRefCon, u.ref, pb ? noErr : kVTVideoDecoderBadDataErr,
					 kVTDecodeInfo_Asynchronous, pb, u.pts, kCMTimeInvalid);
	CVPixelBufferRelease(pb);
}

static OSStatus fake_create(CFAllocatorRef a, CMVideoFormatDescriptionRef f, CFDictionaryRef spec, CFDictionaryRef attrs,
			    const VTDecompressionOutputCallbackRecord *cb, VTDecompressionSessionRef *out) {
	g_cb = *cb;
	return VTDecompressionSessionCreate(a, f, spec, attrs, cb, out);
}

static OSStatus fake_decode(VTDecompressionSessionRef dec, CMSampleBufferRef sb, VTDecodeFrameFlags flags, void *ref,
			    VTDecodeInfoFlags *info) {
	(void)dec;
	const int n = g_taken++;
	CHECK(n < 128 && flags == kVTDecodeFrame_EnableAsynchronousDecompression);
	const CMTime pts = CMSampleBufferGetPresentationTimeStamp(sb);
	g_pts[n] = pts.value;
	if (g_how[n] == REFUSED) return kVTVideoDecoderBadDataErr;
	if (g_how[n] == DROPPED) {
		if (info) *info = kVTDecodeInfo_FrameDropped;
		return noErr;
	}
	if (info) *info = kVTDecodeInfo_Asynchronous;
	CHECK(g_ninside < MAX_ASYNC_INFLIGHT);
	g_inside[g_ninside++] = (struct unit){ ref, pts, n };
	if (g_ninside == 4) {
		g_ninside = 0;
		const int order[4] = { 3, 1, 2, 0 };
		for (int i = 0; i < 4; i++) end_unit(g_inside[order[i]]);
	}
	return noErr;
}

static OSStatus fake_wait(VTDecompressionSessionRef dec) {
	(void)dec;
	g_waits++;
	while (g_ninside > 0) end_unit(g_inside[--g_ninside]);
	return noErr;
}

/* pvg-host: its table is full until the first surface is given back, if g_full says so. */
static bool g_full;
static uint32_t g_handles;

static kern_return_t fake_look_up(mach_port_t bp, const char *name, mach_port_t *port) {
	(void)bp;
	(void)name;
	return mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, port);
}

static mach_msg_return_t fake_msg(mach_msg_header_t *h, mach_msg_option_t option, mach_msg_size_t out, mach_msg_size_t in,
				  mach_port_name_t reply, mach_msg_timeout_t ms, mach_port_name_t notify) {
	(void)option; (void)out; (void)in; (void)reply; (void)ms; (void)notify;
	const mach_msg_id_t id = h->msgh_id;
	if (id == VDEC_MACH_MSG_IMPORT)
		mach_port_deallocate(mach_task_self(), ((vdec_mach_import_msg *)h)->surface.name);
	if (id == VDEC_MACH_MSG_RELEASE) g_full = false;
	h->msgh_id = id | 0x8000;
	if (id == VDEC_MACH_MSG_HELLO) {
		h->msgh_size = sizeof(vdec_mach_hello_ack_msg);
		((vdec_mach_hello_ack_msg *)h)->status = VDEC_MACH_STATUS_OK;
	} else if (id == VDEC_MACH_MSG_IMPORT) {
		vdec_mach_import_ack_msg *ack = (vdec_mach_import_ack_msg *)h;
		memset(&ack->version, 0, sizeof(*ack) - sizeof(*h));
		h->msgh_size = sizeof(*ack);
		ack->status = g_full ? VDEC_MACH_STATUS_FULL : VDEC_MACH_STATUS_OK;
		ack->surface_handle = g_full ? 0 : VDEC_MACH_SURFACE_OWN | ++g_handles;
	}
	return MACH_MSG_SUCCESS;
}

/* The guest. */
static uint8_t g_clip[227];
static int g_guest, g_host;
struct answer { uint32_t err; int first, frames; };
static struct answer g_answer[128];
static int g_nanswer, g_nframe;
static struct { int64_t pts; int n; } g_frame[128];

static void start(const char *name) {
	g_name = name;
	int fd[2], size = 1 << 20;
	CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, fd) == 0);
	for (int i = 0; i < 2; i++) {
		CHECK(setsockopt(fd[i], SOL_SOCKET, SO_SNDBUF, &size, sizeof(size)) == 0);
		CHECK(setsockopt(fd[i], SOL_SOCKET, SO_RCVBUF, &size, sizeof(size)) == 0);
	}
	g_guest = fd[0];
	g_host = fd[1];
	memset(g_how, 0, sizeof(g_how));
	g_ninside = g_taken = g_nanswer = g_nframe = 0;
	const struct vdec_msg_hdr open = { .magic = VDEC_MAGIC, .cmd = VDEC_CMD_OPEN, .extra = VDEC_CODEC_H264,
					   .session_id = VDEC_OPEN_DISPLAY_ORDER | VDEC_OPEN_IOSURFACE };
	CHECK(write(g_guest, &open, sizeof(open)) == sizeof(open));
}

static void ask(uint32_t cmd, int64_t pts, const uint8_t *unit, uint32_t len) {
	const struct vdec_msg_hdr h = { .magic = VDEC_MAGIC, .cmd = cmd, .session_id = 1, .payload_len = len,
					.pts_lo = (uint32_t)pts, .pts_hi = (uint32_t)((uint64_t)pts >> 32),
					.extra = cmd == VDEC_CMD_FREE_SURFACE };
	CHECK(write(g_guest, &h, sizeof(h)) == sizeof(h) && write(g_guest, unit, len) == (ssize_t)len);
}
static void idr(int64_t pts) { ask(VDEC_CMD_DECODE, pts, g_clip, 166); }
static void other(int64_t pts) { ask(VDEC_CMD_DECODE, pts, g_clip + 166, 61); }
static void just(uint32_t cmd) { ask(cmd, 0, g_clip, 0); }

static void run(int answers) {
	shutdown(g_guest, SHUT_WR);
	handle_client(g_host);
	close(g_host);
	struct vdec_msg_hdr h;
	CHECK(read(g_guest, &h, sizeof(h)) == sizeof(h) && h.cmd == VDEC_RSP_OK);
	CHECK(h.extra == (VDEC_FEAT_DISPLAY_ORDER | VDEC_FEAT_IOSURFACE));
	for (int first = 0; read(g_guest, &h, sizeof(h)) == sizeof(h);) {
		if (h.cmd == VDEC_RSP_SURFACE) {
			struct vdec_surface_meta meta;
			CHECK(read(g_guest, &meta, sizeof(meta)) == sizeof(meta));
			g_frame[g_nframe].pts = (int64_t)meta.pts;
			g_frame[g_nframe++].n = ((int)meta.width - 64) / 2;
			continue;
		}
		CHECK(h.cmd == VDEC_RSP_DONE || h.cmd == VDEC_RSP_ERR);
		g_answer[g_nanswer++] = (struct answer){ h.cmd == VDEC_RSP_ERR ? h.extra : 0, first, g_nframe - first };
		first = g_nframe;
	}
	close(g_guest);
	CHECK(g_nanswer == answers);
	CHECK(g_held_bytes == 0 && g_area == 0);
}

/* The frames that came, by the numbers of their units. */
static void came(const int *n, int count) {
	CHECK(g_nframe == count);
	for (int i = 0; i < count; i++) {
		if (g_frame[i].n != n[i]) fprintf(stderr, "frame %d is unit %d, not %d\n", i, g_frame[i].n, n[i]);
		CHECK(g_frame[i].n == n[i] && g_frame[i].pts == g_pts[n[i]]);
	}
}
#define CAME(...) came((const int[]){ __VA_ARGS__ }, sizeof((const int[]){ __VA_ARGS__ }) / sizeof(int))

static void packed_rows(void) {
	g_name = "packed rows";
	struct vdec_layout l = frame_layout(8192, 4352, true);
	CHECK(l.strides == 0x40004000 && l.bytes == 106954752);
	l = frame_layout(193, 129, true);
	CHECK(l.y_row == 386 && l.uv_row == 388 && l.uv_h == 65 && l.bytes == 386 * 129 + 388 * 65);
	CHECK(!frame_layout(8193, 1, true).bytes && !frame_layout(1, 8193, true).bytes);
}

static void a_picture_of_the_wrong_depth(void) {
	start("wrong depth");
	g_how[0] = WRONG_DEPTH;
	idr(0);
	idr(1);
	just(VDEC_CMD_DRAIN);
	run(3);
	CHECK(g_answer[0].err == 3 && !g_answer[0].frames);
	CHECK(!g_answer[1].err && !g_answer[2].err);
	CAME(1);
}

static void av1_waits_once_for_the_whole_unit(void) {
	g_name = "AV1 unit";
	struct vdec_session *s = calloc(1, sizeof(*s));
	/* Only the sample buffer needs a format. The fake decoder works on any Mac. */
	s->codec = VDEC_CODEC_H264;
	CHECK(parse_and_decode(s, g_clip, 166, 0, false) && ensure_decoder(s));
	s->codec = VDEC_CODEC_AV1;
	s->display_order = true;
	struct av1_obu frames[AV1_MAX_FRAMES];
	for (int i = 0; i < AV1_MAX_FRAMES; i++)
		frames[i] = (struct av1_obu){ .whole = g_clip, .whole_len = 1 };
	const enum how failures[][2] = {
		{ BAD, FINE }, { LOST, FINE }, { FINE, REFUSED }, { WRONG_DEPTH, FINE }, { FINE, DROPPED },
	};
	for (size_t i = 0; i < sizeof(failures) / sizeof(*failures); i++) {
		g_waits = g_taken = 0;
		memcpy(g_how, failures[i], sizeof(failures[i]));
		CHECK(!av1_submit_frames(s, frames, 2, 1, true));
		CHECK(g_waits == 1 && g_ninside == 0 && !s->nheld);
	}
	g_waits = g_taken = 0;
	memset(g_how, 0, sizeof(g_how));
	CHECK(av1_submit_frames(s, frames, 2, (uint64_t)-7, true));
	CHECK(g_waits == 1 && g_taken == 2 && !g_ninside);
	CHECK(s->nheld == 1 && s->held[0].w == 66 && s->held[0].pts == -7);
	held_drop(s);
	CHECK(av1_submit_frames(s, frames, AV1_MAX_FRAMES, 3, false));
	CHECK(g_waits == 2 && !g_ninside && !s->nheld);
	session_destroy(s);
	free(s);
}

static void units_that_end_out_of_order(void) {
	start("out of order");
	idr(0);
	other(4); other(2); other(1); other(3);
	just(VDEC_CMD_DRAIN);
	idr(10);
	other(12); other(12); other(12); other(12);
	just(VDEC_CMD_DRAIN);
	other(12); other(11); other(12); other(11);
	just(VDEC_CMD_FLUSH); /* nothing of the last four, but for what had left before */
	other(7); other(7); other(7); other(7);
	just(VDEC_CMD_DRAIN);
	run(22);
	for (int i = 0; i < g_nanswer; i++) CHECK(g_answer[i].err == 0);
	const int flushed = g_answer[15].first + g_answer[15].frames - g_answer[12].first;
	CHECK(g_answer[16].frames == 0 && flushed == g_nframe - 14);
	memmove(&g_frame[10], &g_frame[10 + flushed], sizeof(g_frame[0]) * 4);
	g_nframe -= flushed;
	CAME(0, 3, 2, 4, 1, 5, 6, 7, 8, 9, 14, 15, 16, 17);
}

static void units_without_a_picture(void) {
	start("without a picture");
	g_how[1] = BAD; g_how[3] = REFUSED; g_how[4] = DROPPED; g_how[6] = LOST; g_how[8] = BAD;
	idr(0);
	for (int i = 1; i <= 7; i++) other(i);
	just(VDEC_CMD_DRAIN);
	other(8);  /* bad, and nobody knows before unit 11 went in */
	idr(9);
	other(10);
	other(11);
	just(VDEC_CMD_DRAIN);
	run(14);
	CAME(0, 2, 5, 7, 9, 10, 11);
	/* Units 3 and 4 say it themselves, unit 1 is known with unit 6, and unit 6 is forgotten by the
	 * DRAIN, unit 8 by the IDR behind it. */
	for (int i = 0; i < g_nanswer; i++) CHECK(g_answer[i].err == (i == 3 || i == 4 || i == 6 ? 3u : 0u));
}

static void a_host_without_room(void) {
	/* The bad unit ends in the same DECODE that first has more frames than it may keep. */
	enum { UNITS = 40, WRONG = 14, FIRST = 16 };
	start("no room");
	g_full = true;
	g_how[WRONG] = BAD;
	idr(0);
	for (int i = 1; i < UNITS; i++) other(i);
	just(VDEC_CMD_FREE_SURFACE);
	other(100);
	just(VDEC_CMD_DRAIN);
	run(UNITS + 3);
	/* No frame, no word of the bad unit, and in the end no unit is taken any more. */
	const int taken = g_taken - 1;
	CHECK(g_pts[taken] == 100 && taken == MAX_ASYNC_PICTURES + 1);
	for (int i = 0; i < taken; i++) CHECK(g_pts[i] == i);
	for (int i = 0; i < UNITS; i++) {
		CHECK(g_answer[i].frames == 0 && (g_answer[i].err == 0 || g_answer[i].err == VDEC_ERR_BACKPRESSURE));
		CHECK((i < taken && i != FIRST) || g_answer[i].err == VDEC_ERR_BACKPRESSURE);
	}
	/* There is room: every picture there was, the bad unit's error, then nothing is left of either. */
	CHECK(g_answer[UNITS].err == 0 && g_answer[UNITS + 1].err == 3 && g_answer[UNITS + 2].err == 0);
	CHECK(g_nframe == taken);
	for (int i = 0; i < g_nframe; i++) CHECK(g_frame[i].n == (i < WRONG ? i : i + 1));
}

#ifdef VDEC_TIMING
static void more_units_than_timing_slots(void) {
	g_name = "timing";
	struct vdec_session *s = calloc(1, sizeof(*s));
	s->timing = calloc(VDEC_TIMING_MAX, sizeof(*s->timing));
	struct vdec_timing *last = &s->timing[VDEC_TIMING_MAX - 1];
	s->display_order = true;
	s->ntiming = VDEC_TIMING_MAX;
	last->written = 7;
	timing_written(s);
	CHECK(last->written == 7);
	for (int async = 0; async < 2; async++) {
		s->async_mode = async;
		last->written = 9; /* as frame_emit_iosurface() leaves it */
		timing_move(s, VDEC_TIMING_MAX, 7);
		CHECK(last->written == 7);
	}
	timing_move(s, 5, 7);
	CHECK(last->written == 7 && s->timing[5].written > 7);
	s->ntiming--;
	timing_written(s);
	CHECK(s->timing[VDEC_TIMING_MAX - 2].written > 7 && last->written == 7);
	free(s->timing);
	free(s);
}
#endif

int main(int argc, char **argv) {
	g_name = "clip";
	FILE *f = argc == 2 ? fopen(argv[1], "rb") : NULL;
	CHECK(f && fread(g_clip, 1, sizeof(g_clip), f) == sizeof(g_clip));
	fclose(f);
	g_vdec_service = "none";
	packed_rows();
	av1_waits_once_for_the_whole_unit();
	a_picture_of_the_wrong_depth();
	units_that_end_out_of_order();
	units_without_a_picture();
	a_host_without_room();
#ifdef VDEC_TIMING
	more_units_than_timing_slots();
#endif
	return 0;
}
