/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#pragma once

/* A chroma sample is a pair even at an odd right edge. FRAME carries both
 * packed row sizes in bytes, independent of the pixel buffer's padding. */
struct vdec_layout {
	size_t y_row, uv_row, uv_h, bytes;
	uint32_t strides;
};

static struct vdec_layout frame_layout(size_t w, size_t h, bool ten_bit) {
	if (!w || !h || w > VDEC_MAX_SIDE || h > VDEC_MAX_SIDE) return (struct vdec_layout){0};
	const size_t sample = ten_bit ? 2 : 1;
	const size_t y = w * sample, uv = (w + (w & 1)) * sample, uv_h = (h + 1) / 2;
	return (struct vdec_layout){
		.y_row = y, .uv_row = uv, .uv_h = uv_h, .bytes = y * h + uv * uv_h,
		.strides = (uint32_t)(y | (uv << 16)),
	};
}

struct vdec_planes {
	const uint8_t *y, *uv;
	size_t y_stride, uv_stride;
};

static bool frame_lock(CVPixelBufferRef pb, struct vdec_layout layout, struct vdec_planes *p) {
	if (!layout.bytes || CVPixelBufferGetPlaneCount(pb) != 2 ||
	    CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess)
		return false;
	p->y = CVPixelBufferGetBaseAddressOfPlane(pb, 0);
	p->uv = CVPixelBufferGetBaseAddressOfPlane(pb, 1);
	p->y_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0);
	p->uv_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 1);
	if (p->y && p->uv && p->y_stride >= layout.y_row && p->uv_stride >= layout.uv_row &&
	    CVPixelBufferGetHeightOfPlane(pb, 0) >= CVPixelBufferGetHeight(pb) &&
	    CVPixelBufferGetHeightOfPlane(pb, 1) >= layout.uv_h)
		return true;
	CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
	return false;
}

/* Display order and compression need a packed copy. */
static uint8_t *frame_pack(CVPixelBufferRef pb, struct vdec_layout layout) {
	struct vdec_planes p;
	if (!frame_lock(pb, layout, &p)) return NULL;
	const size_t h = CVPixelBufferGetHeight(pb);
	uint8_t *packed = malloc(layout.bytes);
	if (packed) {
		for (size_t row = 0; row < h; row++)
			memcpy(packed + row * layout.y_row, p.y + row * p.y_stride, layout.y_row);
		for (size_t row = 0; row < layout.uv_h; row++)
			memcpy(packed + h * layout.y_row + row * layout.uv_row, p.uv + row * p.uv_stride, layout.uv_row);
	}
	CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
	return packed;
}

static bool write_plane_rows(struct vdec_transport *io, const uint8_t *src, size_t stride,
			     size_t row_bytes, size_t rows) {
	if (stride == row_bytes)
		return write_all(io, src, row_bytes * rows);
	uint8_t chunk[65536];
	if (row_bytes > sizeof(chunk)) {
		for (size_t row = 0; row < rows; row++) {
			if (!write_all(io, src + row * stride, row_bytes))
				return false;
		}
		return true;
	}
	size_t filled = 0;
	for (size_t row = 0; row < rows; row++) {
		if (filled + row_bytes > sizeof(chunk)) {
			if (!write_all(io, chunk, filled))
				return false;
			filled = 0;
		}
		memcpy(chunk + filled, src + row * stride, row_bytes);
		filled += row_bytes;
	}
	return filled == 0 || write_all(io, chunk, filled);
}

#ifdef VDEC_TIMING
/* The writers count a frame for the last DECODE, whose slot display order has closed by then. Once
 * every slot is used that one is no longer the last DECODE's: nothing is counted any more. */
static void timing_written(struct vdec_session *s) {
	if (!s->timing || s->ntiming >= VDEC_TIMING_MAX) return;
	const size_t slot = s->display_order && s->ntiming > 0 ? s->ntiming - 1 : s->ntiming;
	s->timing[slot].written = mach_absolute_time();
}
#endif

/* Immediate output and READ_SURFACE stream the same rows without a full-frame copy. */
static bool frame_write_pb_raw(struct vdec_session *s, int64_t pts, CVPixelBufferRef pb) {
	const size_t w = CVPixelBufferGetWidth(pb), h = CVPixelBufferGetHeight(pb);
	const struct vdec_layout layout = frame_layout(w, h, s->ten_bit);
	struct vdec_planes p;
	if (!frame_lock(pb, layout, &p)) return false;
#ifdef VDEC_TIMING
	if (!s->iosurface && s->timing && s->ntiming < VDEC_TIMING_MAX)
		s->timing[s->ntiming].copied = mach_absolute_time();
#endif
	bool ok = send_hdr(s->io, VDEC_RSP_FRAME, s->id, (uint32_t)layout.bytes, (uint64_t)pts,
			   (uint32_t)w, (uint32_t)h, layout.strides) &&
		  write_plane_rows(s->io, p.y, p.y_stride, layout.y_row, h) &&
		  write_plane_rows(s->io, p.uv, p.uv_stride, layout.uv_row, layout.uv_h);
	CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
	if (!ok || s->iosurface) return ok;
	s->frame_count++;
	s->raw_bytes += layout.bytes;
	s->payload_bytes += layout.bytes;
#ifdef VDEC_TIMING
	timing_written(s);
#endif
	s->last_out_pts = pts;
	s->any_out = true;
	return true;
}

static void frame_write(struct vdec_session *s, int64_t pts, size_t w, size_t h,
			const uint8_t *packed, size_t bytes) {
	if (s->send_err) return;
	uint32_t extra = frame_layout(w, h, s->ten_bit).strides;
	/* The guest serial driver consumes each frame in thousands of small transfers.
	 * Limit temporary space to one block and skip compression unless it saves at least 1/8. */
	s->frame_count++;
	s->raw_bytes += bytes;
	uint32_t cmd = VDEC_RSP_FRAME;
	size_t capacity = bytes - bytes / 8;
	uint8_t *block = s->lz4 && !s->prefer_raw ? malloc(capacity) : NULL;
	if (block) {
		size_t n = compression_encode_buffer(block, capacity, packed, bytes, NULL, COMPRESSION_LZ4_RAW);
		if (n > 0) {
			cmd = VDEC_RSP_LZ4;
			packed = block;
			bytes = n;
		}
	}
	s->payload_bytes += bytes;
	if (!send_hdr(s->io, cmd, s->id, (uint32_t)bytes, (uint64_t)pts, (uint32_t)w, (uint32_t)h, extra) ||
	    !write_all(s->io, packed, bytes))
		s->send_err = 1;
	free(block);
#ifdef VDEC_TIMING
	timing_written(s);
#endif
	s->last_out_pts = pts;
	s->any_out = true;
}

#ifdef VDEC_TIMING
/* In asynchronous mode the last DECODE may still be inside VideoToolbox, so its slot gets back what
 * it had, and the time goes to the DECODE the frame came from, if that one has a slot. The last
 * slot of all also gets it back in a synchronous session. */
static void timing_move(struct vdec_session *s, size_t slot, uint64_t before) {
	if (!s->timing || !s->ntiming || (!s->async_mode && s->ntiming < VDEC_TIMING_MAX)) return;
	s->timing[s->ntiming - 1].written = before;
	if (s->async_mode && !s->send_err && slot < s->ntiming) s->timing[slot].written = mach_absolute_time();
}
#endif

/* Writes the earliest held frames until at most `keep` wait. */
static void held_emit(struct vdec_session *s, size_t keep) {
	while (s->nheld > keep && !s->send_err) {
		struct vdec_held f = s->held[0];
#ifdef VDEC_TIMING
		const uint64_t before = s->timing && s->ntiming ? s->timing[s->ntiming - 1].written : 0;
#endif
		if (f.pb) {
			frame_emit_iosurface(s, f.pts, f.pb);
			if (s->backpressure)
				break; /* retain picture until guest calls FREE_SURFACE + DRAIN */
			s->nheld--;
			g_held_bytes -= f.bytes;
			memmove(&s->held[0], &s->held[1], sizeof(s->held[0]) * s->nheld);
			CVPixelBufferRelease(f.pb);
		} else {
			s->nheld--;
			g_held_bytes -= f.bytes;
			memmove(&s->held[0], &s->held[1], sizeof(s->held[0]) * s->nheld);
			frame_write(s, f.pts, f.w, f.h, f.packed, f.bytes);
			free(f.packed);
		}
#ifdef VDEC_TIMING
		timing_move(s, f.slot, before);
#endif
	}
}

static void held_drop(struct vdec_session *s) {
	for (size_t i = 0; i < s->nheld; i++) {
		g_held_bytes -= s->held[i].bytes;
		if (s->held[i].pb)
			CVPixelBufferRelease(s->held[i].pb);
		else
			free(s->held[i].packed);
	}
	s->nheld = 0;
	s->any_out = false;
	s->late = 0;
}

/* Keeps held[] sorted by presentation time, decode order among equal times. Takes packed or pb. */
static void held_insert(struct vdec_session *s, uint8_t *packed, CVPixelBufferRef pb,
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
	if (s->nheld == MAX_HELD) {
		held_emit(s, MAX_HELD - 1);
		if (s->nheld == MAX_HELD) {
			if (pb)
				CVPixelBufferRelease(pb);
			else
				free(packed);
			return;
		}
	}
	size_t i = s->nheld;
	while (i > 0 && s->held[i - 1].pts > pts) i--;
	memmove(&s->held[i + 1], &s->held[i], sizeof(s->held[0]) * (s->nheld - i));
	s->held[i] = (struct vdec_held){ .packed = packed, .pb = pb, .bytes = bytes, .w = (uint32_t)w, .h = (uint32_t)h,
					 .pts = pts };
#ifdef VDEC_TIMING
	s->held[i].slot = s->hold_slot;
#endif
	s->nheld++;
	g_held_bytes += bytes;
	/* Over the connection's budget: this session's earliest frames leave now. Either that
	 * brings the total back under it or this session holds nothing, so the total stays
	 * bounded by the budget whatever the other sessions hold. */
	while (g_held_bytes > MAX_HELD_BYTES && s->nheld > 0 && !s->backpressure && !s->send_err)
		held_emit(s, s->nheld - 1);
}

#include "vdec_async.h"

/* One callback per AV1 frame. Only the last one has a picture to hand back. */
struct av1_result {
	bool decoded;
	CVPixelBufferRef *output;
};

static void output_picture(struct vdec_session *s, CVPixelBufferRef pb, int64_t pts_val);

static void dec_callback(void *decompressionOutputRefCon, void *sourceFrameRefCon,
			 OSStatus status, VTDecodeInfoFlags infoFlags,
			 CVImageBufferRef imageBuffer, CMTime pts, CMTime dur) {
	struct vdec_session *s = decompressionOutputRefCon;
	(void)infoFlags;
	(void)dur;
	/* VideoToolbox converts to the negotiated depth, including after a format change. */
	CVPixelBufferRef pb = (CVPixelBufferRef)imageBuffer;
	if (status == noErr && pb && pb_fourcc(pb) != (s->ten_bit ? VDEC_FOURCC_P010 : VDEC_FOURCC_NV12))
		status = kVTVideoDecoderBadDataErr;
	if (s->async_mode) {
		async_callback(s, (uintptr_t)sourceFrameRefCon, status, pb,
			       CMTIME_IS_VALID(pts) ? pts.value : 0);
		return;
	}
	if (sourceFrameRefCon) {
		struct av1_result *result = sourceFrameRefCon;
		result->decoded = status == noErr && pb;
		if (result->decoded && result->output) *result->output = CVPixelBufferRetain(pb);
		return;
	}
	if (status != noErr || !pb) s->send_err = s->dec_err = 1;
	if (s->send_err || s->unseen) return;
	output_picture(s, pb, CMTIME_IS_VALID(pts) ? pts.value : 0);
}

static void output_picture(struct vdec_session *s, CVPixelBufferRef pb, int64_t pts_val) {
#ifdef VDEC_TIMING
	struct vdec_timing *tm = s->timing && s->ntiming < VDEC_TIMING_MAX ? &s->timing[s->ntiming] : NULL;
	if (tm) tm->callback = mach_absolute_time();
#endif
	if (!s->iosurface && !s->display_order && (!s->lz4 || s->prefer_raw)) {
		if (!frame_write_pb_raw(s, pts_val, pb)) s->send_err = 1;
		return;
	}
	const size_t w = CVPixelBufferGetWidth(pb), h = CVPixelBufferGetHeight(pb);
	const struct vdec_layout layout = frame_layout(w, h, s->ten_bit);
	if (s->iosurface) {
		if (!layout.bytes || !CVPixelBufferGetIOSurface(pb)) {
			s->send_err = 1;
			return;
		}
#ifdef VDEC_TIMING
		if (tm) tm->copied = mach_absolute_time();
#endif
		if (s->display_order) {
			held_insert(s, NULL, CVPixelBufferRetain(pb), layout.bytes, w, h, pts_val);
			return;
		}
		frame_emit_iosurface(s, pts_val, pb);
		return;
	}
	uint8_t *packed = frame_pack(pb, layout);
	if (!packed) { s->send_err = 1; return; }
#ifdef VDEC_TIMING
	if (tm) tm->copied = mach_absolute_time();
#endif
	if (s->display_order) {
		held_insert(s, packed, NULL, layout.bytes, w, h, pts_val);
		return;
	}
	frame_write(s, pts_val, w, h, packed, layout.bytes);
	free(packed);
}

static void session_destroy(struct vdec_session *s) {
	/* First of all: no callback runs any more behind this. */
	async_drop(s);
	if (s->frame_count && log_line()) {
		if (s->iosurface) {
			fprintf(stderr, "guesthouse-vdec: session %u: iosurface, %llu frames, %llu byte readbacks\n",
				s->id, (unsigned long long)s->frame_count, (unsigned long long)s->surface_reads);
		} else {
			const char *mode = s->lz4 ? "lz4-capable" : "raw";
			fprintf(stderr, "guesthouse-vdec: session %u: %s, %llu frames, %llu %s bytes, %llu payload bytes\n",
				s->id, mode, (unsigned long long)s->frame_count, (unsigned long long)s->raw_bytes,
				s->ten_bit ? "P010" : "NV12", (unsigned long long)s->payload_bytes);
		}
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
		VTDecompressionSessionInvalidate(s->dec);
		CFRelease(s->dec);
		s->dec = NULL;
	}
	if (s->async_sync_init) {
		pthread_cond_destroy(&s->async_cv);
		pthread_mutex_destroy(&s->async_mu);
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

static bool decoder_for(struct vdec_session *s, CMVideoFormatDescriptionRef fmt);

/* The decoder for the parameter sets the session has (H.264 and HEVC). */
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
	return st == noErr && fmt && decoder_for(s, fmt);
}

/* Makes the session's decoder one for `fmt`, which it takes. */
static bool decoder_for(struct vdec_session *s, CMVideoFormatDescriptionRef fmt) {
	/* The picture size is the guest's word (its stream's headers). A decoder is made only for one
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
	/* Frames of the sets before are put in order by the depth of those sets. */
	if (s->async_mode) async_wait_and_drain(s);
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
	OSType pix_fmt = s->ten_bit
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
	OSStatus st = VTDecompressionSessionCreate(kCFAllocatorDefault, s->fmt,
						   (__bridge CFDictionaryRef)spec,
						   (__bridge CFDictionaryRef)attrs,
						   &cb, &s->dec);
	s->params_dirty = false;
	if (st == noErr && s->dec && log_line()) {
		CFTypeRef hardware = NULL;
		VTSessionCopyProperty(s->dec, kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder,
				      kCFAllocatorDefault, &hardware);
		fprintf(stderr, "guesthouse-vdec: session %u: hardware %s, codec %u, %dx%d, %s order (%s%s)\n", s->id,
			hardware == kCFBooleanTrue ? "yes" : hardware == kCFBooleanFalse ? "no" : "unknown",
			s->codec, dim.width, dim.height, s->display_order ? "display" : "decode",
			s->iosurface ? "iosurface" : "bytes", s->async_mode ? ", asynchronous" : "");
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

/* A sample into the decoder of an asynchronous session, after async_make_room(). A unit gets its
 * number here and nowhere before, so one that failed earlier leaves no gap, and from here on every
 * end of it goes through async_put(). */
static OSStatus async_submit(struct vdec_session *s, CMSampleBufferRef sb, bool idr) {
	struct vdec_async_unit unit;
	pthread_mutex_lock(&s->async_mu);
	if (s->async_inflight >= MAX_ASYNC_INFLIGHT || s->nready + s->async_inflight >= MAX_ASYNC_READY) {
		pthread_mutex_unlock(&s->async_mu);
		return kVTAllocationFailedErr;
	}
	const uint64_t seq = ++s->async_seq;
	if (idr) s->last_idr_seq = seq;
	for (size_t i = 0; i < MAX_ASYNC_INFLIGHT; i++) {
		if (s->async_unit[i].seq) continue;
		s->async_unit[i].seq = seq;
#ifdef VDEC_TIMING
		s->async_unit[i].slot = s->ntiming;
#endif
		s->async_inflight++;
		break;
	}
	pthread_mutex_unlock(&s->async_mu);
	VTDecodeInfoFlags info = 0;
	OSStatus st = VTDecompressionSessionDecodeFrame(s->dec, sb, kVTDecodeFrame_EnableAsynchronousDecompression,
							async_ref(seq, idr), &info);
	/* After an error no callback comes, and that of a unit dropped inside the call, if there is one,
	 * has run. In every other case the callback takes the unit off the list, now or later. */
	const bool dropped = (info & kVTDecodeInfo_FrameDropped) && !(info & kVTDecodeInfo_Asynchronous);
	if (st != noErr || dropped) {
		pthread_mutex_lock(&s->async_mu);
		if (async_unit_end(s, seq, &unit)) async_put(s, (struct vdec_async_out){ .seq = seq });
		pthread_mutex_unlock(&s->async_mu);
	}
	return st;
}

#ifdef VDEC_TIMING
static void timing_waited(struct vdec_session *s) {
	if (s->timing && s->ntiming < VDEC_TIMING_MAX) s->timing[s->ntiming++].waited = mach_absolute_time();
}
#endif

/* An asynchronous session owns a copy. AV1 waits before the caller frees the unit. */
static bool submit_unit(struct vdec_session *s, const uint8_t *unit, size_t len, uint64_t pts,
			struct av1_result *av1) {
	bool ok = true;
	CMBlockBufferRef bb = NULL;
	void *copy = NULL;
	if (s->async_mode) {
		/* VideoToolbox reads the unit after the caller has freed it: the block buffer gets a
		 * copy, and frees it. */
		copy = malloc(len);
		if (!copy) return false;
		memcpy(copy, unit, len);
	}
	OSStatus st = CMBlockBufferCreateWithMemoryBlock(kCFAllocatorDefault, copy ? copy : (void *)unit, len,
							 copy ? kCFAllocatorMalloc : kCFAllocatorNull, NULL, 0, len,
							 0, &bb);
	if (copy && (st != noErr || !bb)) free(copy);
	if (st == noErr && bb) {
		CMSampleBufferRef sb = NULL;
		CMSampleTimingInfo ti = {
			.duration = kCMTimeInvalid,
			.presentationTimeStamp = CMTimeMake((int64_t)pts, 10000000),
			.decodeTimeStamp = kCMTimeInvalid,
		};
		st = CMSampleBufferCreateReady(kCFAllocatorDefault, bb, s->fmt, 1, 1, &ti, 1, &len, &sb);
		if (st == noErr && sb) {
#ifdef VDEC_TIMING
			if (!s->timing) s->timing = calloc(VDEC_TIMING_MAX, sizeof(*s->timing));
			if (s->timing && s->ntiming < VDEC_TIMING_MAX && !s->timing[s->ntiming].submit)
				s->timing[s->ntiming].submit = mach_absolute_time();
#endif
			VTDecodeFrameFlags flags = av1 ? kVTDecodeFrame_EnableAsynchronousDecompression : 0;
			st = s->async_mode ? async_submit(s, sb, s->cur_idr)
					   : VTDecompressionSessionDecodeFrame(s->dec, sb, flags, av1, NULL);
#ifdef VDEC_TIMING
			if (!av1) timing_waited(s);
#endif
			CFRelease(sb);
		}
		CFRelease(bb);
		if (st != noErr) ok = false;
	} else {
		if (bb) CFRelease(bb);
		ok = false;
	}
	return ok;
}

/* H.264 and HEVC: an Annex B access unit. */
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
		const bool waiting = frames_waiting(s) > 0;
		const int64_t newest = s->async_mode ? s->async_newest : waiting ? s->held[s->nheld - 1].pts : 0;
		bool continuous = no_leading && !s->params_dirty && waiting && newest <= (int64_t)pts;
		if (!ensure_decoder(s)) {
			free(avcc);
			return false;
		}
		/* Every frame decoded before an IDR or BLA is shown before it. */
		if (s->display_order && idr && !continuous) {
			if (s->async_mode) async_wait_and_drain(s);
			held_emit(s, 0);
		}
		if (!async_make_room(s)) {
			free(avcc);
			return false;
		}
		const bool alone = frames_waiting(s) == 0;
		if (alone || s->async_newest < (int64_t)pts) s->async_newest = (int64_t)pts;
		s->cur_idr = idr;
		s->order.consecutive = s->display_order && alone && s->codec == VDEC_CODEC_H264 &&
				       h264_consecutive(s, slice, slice_len, idr);
		ok = submit_unit(s, avcc, avcc_len, pts, NULL);
		/* H.264 IDRs and HEVC random access pictures without leading
		 * pictures are first in display order. Don't wait for the DPB
		 * to fill before a player can paint a seek preview. */
		if (s->display_order) {
			/* An asynchronous session waits only for a picture that is due now, which every
			 * one is in a stream that declares no reordering. For any other the answer
			 * takes along what is ready, and the rest leaves with a later one. */
			if (s->async_mode && ((no_leading && !continuous) || s->order.consecutive || !s->reorder))
				async_wait_and_drain(s);
			else
				async_drain_ready(s);
			bool immediate = (no_leading && !continuous) || (s->order.consecutive && !s->late);
			held_emit(s, immediate ? 0 : s->reorder);
		}
	}
	free(avcc);
	return ok;
}

/* A VP9 format description: no parameter sets, but a vpcC atom. The range is written as limited
 * whatever the stream says: VideoToolbox then hands the samples out as they are in the stream, and
 * the guest, which reads the stream's headers itself, knows what they mean. */
static CMVideoFormatDescriptionRef vp9_format_description(const struct vp9_format *f) {
	const uint8_t atom[12] = {
		1, 0, 0, 0,                                /* version 1 */
		(uint8_t)f->profile,
		62,                                        /* level 6.2: the most there is */
		(uint8_t)(f->bits << 4 | 1u << 1),         /* 4:2:0, limited range */
		1, 1, 1,                                   /* BT.709 */
		0, 0,
	};
	NSDictionary *extensions = @{
		(__bridge NSString *)kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms : @{
			@"vpcC" : [NSData dataWithBytes:atom length:sizeof(atom)],
		},
	};
	CMVideoFormatDescriptionRef fmt = NULL;
	OSStatus st = CMVideoFormatDescriptionCreate(kCFAllocatorDefault, kCMVideoCodecType_VP9, (int32_t)f->w,
						     (int32_t)f->h, (__bridge CFDictionaryRef)extensions, &fmt);
	return st == noErr ? fmt : NULL;
}

/* VA-API wants even a hidden picture. A temporal unit returns only a shown one. */
static bool decode_vp9(struct vdec_session *s, const uint8_t *buf, size_t len, uint64_t pts) {
	struct vp9_format fmt = s->vp9;
	uint8_t have = s->vp9_have;
	s->vp9_have = 0; /* until this unit is decoded: only a whole frame helps after one that was not */
	s->too_large = false;
	bool show = true;
	if (!vp9_unit_read(buf, len, &fmt, &have, s->temporal ? &show : NULL)) return false;
	if (!s->dec || memcmp(&fmt, &s->vp9, sizeof(fmt)) != 0) {
		CMVideoFormatDescriptionRef desc = vp9_format_description(&fmt);
		if (!desc || !decoder_for(s, desc)) return false;
		s->vp9 = fmt;
	}
	/* Pictures come in the order they are shown in, and time may start again at any of them. */
	s->cur_idr = true;
	s->dec_err = 0;
	s->unseen = !show;
	const bool ok = submit_unit(s, buf, len, pts, NULL);
	s->unseen = false;
	if (!ok || s->dec_err) return false;
	s->vp9_have = have;
	if (s->display_order) held_emit(s, 0);
	return true;
}

/* An AV1 format description: an av1C atom, which has the sequence header in it. */
static CMVideoFormatDescriptionRef av1_format_description(const struct av1_sequence *q, const struct av1_obu *obu) {
	NSMutableData *atom = [NSMutableData dataWithBytes:(const uint8_t[4]){
		0x81,                                      /* version 1 */
		(uint8_t)q->level,                         /* profile 0 */
		(uint8_t)(q->tier << 7 | (q->bits == 10 ? 0x40u : 0u) | 0x0cu), /* 4:2:0 */
		0,
	} length:4];
	[atom appendBytes:obu->whole length:obu->whole_len];
	NSDictionary *extensions = @{
		(__bridge NSString *)kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms : @{@"av1C" : atom},
	};
	CMVideoFormatDescriptionRef fmt = NULL;
	OSStatus st = CMVideoFormatDescriptionCreate(kCFAllocatorDefault, kCMVideoCodecType_AV1, (int32_t)q->max_w,
						     (int32_t)q->max_h, (__bridge CFDictionaryRef)extensions, &fmt);
	return st == noErr ? fmt : NULL;
}

/* A guest may send a reference again before the picture it wants. Submit both before
 * waiting. Even on a partial submission the unit and callback slots must stay alive. */
static bool av1_submit_frames(struct vdec_session *s, const struct av1_obu *frames, size_t n,
			       uint64_t pts, bool show) {
	struct av1_result results[AV1_MAX_FRAMES] = {0};
	CVPixelBufferRef pb = NULL;
	if (show) results[n - 1].output = &pb;
	bool ok = true;
	for (size_t i = 0; i < n && ok; i++)
		ok = submit_unit(s, frames[i].whole, frames[i].whole_len, pts, &results[i]);
	if (VTDecompressionSessionWaitForAsynchronousFrames(s->dec) != noErr) ok = false;
	for (size_t i = 0; i < n; i++) ok &= results[i].decoded;
	if (ok && pb && !s->send_err) output_picture(s, pb, (int64_t)pts);
	CVPixelBufferRelease(pb);
#ifdef VDEC_TIMING
	timing_waited(s);
#endif
	return ok;
}

/* AV1: a sequence header and one frame or more. After a frame that was not decoded only one
 * that needs no other helps.
 *
 * VideoToolbox makes pictures of the size the stream says, whatever the format description does, so
 * the sizes in the stream are the ones to look at. */
static bool decode_av1(struct vdec_session *s, const uint8_t *buf, size_t len, uint64_t pts) {
	struct av1_obu sequence, frames[AV1_MAX_FRAMES];
	struct av1_sequence q;
	struct av1_slots slots = s->av1;
	s->av1 = (struct av1_slots){0};
	s->too_large = false;
	const size_t n = av1_unit_read(buf, len, &sequence, frames, s->temporal);
	if (!n || !av1_sequence_read(sequence.payload, sequence.payload_len, &q)) return false;
	const bool same = s->dec && s->av1_sequence_len == sequence.whole_len &&
			  memcmp(s->av1_sequence, sequence.whole, sequence.whole_len) == 0;
	if (!same) slots = (struct av1_slots){0};
	bool show = true;
	for (size_t i = 0; i < n; i++) {
		if (!av1_frame_read(&frames[i], &q, &slots, s->temporal ? &show : NULL)) return false;
		if (s->temporal && show && i + 1 < n) return false;
	}
	if (!same) {
		s->av1_sequence_len = 0;
		CMVideoFormatDescriptionRef desc = av1_format_description(&q, &sequence);
		if (!desc || !decoder_for(s, desc)) return false;
		memcpy(s->av1_sequence, sequence.whole, sequence.whole_len);
		s->av1_sequence_len = sequence.whole_len;
	}
	s->cur_idr = true; /* as with VP9: pictures come in the order they are shown in */
	s->dec_err = 0;
	if (n > 1 && !g_vdec_sync) {
		if (!av1_submit_frames(s, frames, n, pts, show)) return false;
	} else {
		for (size_t i = 0; i < n; i++) {
			s->unseen = i + 1 < n || !show;
			const bool ok = submit_unit(s, frames[i].whole, frames[i].whole_len, pts, NULL);
			s->unseen = false;
			if (!ok || s->dec_err) return false;
		}
	}
	s->av1 = slots;
	if (s->display_order) held_emit(s, 0);
	return true;
}

/* Whether this Mac decodes the codec. Its answer to an OPEN is how a guest learns that. */
static bool codec_known(uint32_t codec) {
	static int vp9 = -1, av1 = -1;
	switch (codec) {
	case VDEC_CODEC_H264:
	case VDEC_CODEC_HEVC:
		return true;
	case VDEC_CODEC_VP9:
		if (vp9 < 0) {
			VTRegisterSupplementalVideoDecoderIfAvailable(kCMVideoCodecType_VP9);
			vp9 = VTIsHardwareDecodeSupported(kCMVideoCodecType_VP9);
		}
		return vp9 > 0;
	case VDEC_CODEC_AV1: /* from M3 on */
		if (av1 < 0) av1 = VTIsHardwareDecodeSupported(kCMVideoCodecType_AV1);
		return av1 > 0;
	default:
		return false;
	}
}

static bool codec_has_parameter_sets(uint32_t codec) {
	return codec == VDEC_CODEC_H264 || codec == VDEC_CODEC_HEVC;
}

/* What a DECODE brings. */
static bool decode_unit(struct vdec_session *s, const uint8_t *buf, size_t len, uint64_t pts) {
	switch (s->codec) {
	case VDEC_CODEC_VP9:
		return decode_vp9(s, buf, len, pts);
	case VDEC_CODEC_AV1:
		return decode_av1(s, buf, len, pts);
	default:
		return parse_and_decode(s, buf, len, pts, true);
	}
}
