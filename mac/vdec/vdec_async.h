/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#pragma once

/* Units go to VideoToolbox with their number and whether they are an IDR or BLA. */
static void *async_ref(uint64_t seq, bool idr) {
	return (void *)(uintptr_t)(seq << 1 | (idr ? 1 : 0));
}

/* Takes a unit off the list of those inside VideoToolbox, with async_mu held. False if it is not
 * there: a unit is counted once, however VideoToolbox ends it. */
static bool async_unit_end(struct vdec_session *s, uint64_t seq, struct vdec_async_unit *unit) {
	for (size_t i = 0; i < MAX_ASYNC_INFLIGHT; i++) {
		if (!seq || s->async_unit[i].seq != seq) continue;
		*unit = s->async_unit[i];
		s->async_unit[i].seq = 0;
		s->async_inflight--;
		pthread_cond_signal(&s->async_cv);
		return true;
	}
	return false;
}

/* What became of a unit, with async_mu held. async_submit() kept the place for it. */
static void async_put(struct vdec_session *s, struct vdec_async_out out) {
	if (s->async_flushing) return;
	if (!out.pb && s->async_dec_err < out.seq) s->async_dec_err = out.seq;
	CVPixelBufferRetain(out.pb);
	s->ready[s->nready++] = out;
}

/* On VideoToolbox's thread. The transport, held[], the error flags and everything else of the
 * session belong to the main thread, which takes the picture from ready[]. */
static void async_callback(struct vdec_session *s, uintptr_t ref, OSStatus status, CVPixelBufferRef pb,
			   int64_t pts) {
	struct vdec_async_unit unit;
	struct vdec_async_out out = { .seq = (uint64_t)ref >> 1, .pts = pts, .idr = (ref & 1) != 0 };
	if (status == noErr && pb) {
		out.pb = pb;
		out.w = (uint32_t)CVPixelBufferGetWidth(pb);
		out.h = (uint32_t)CVPixelBufferGetHeight(pb);
	}
	pthread_mutex_lock(&s->async_mu);
	if (async_unit_end(s, out.seq, &unit)) {
#ifdef VDEC_TIMING
		out.slot = unit.slot;
		out.callback = mach_absolute_time();
#endif
		async_put(s, out);
	}
	pthread_mutex_unlock(&s->async_mu);
}

/* Main thread: unit `seq` gave no picture. */
static void async_failed(struct vdec_session *s, uint64_t seq) {
	s->dec_err = 1;
	if (s->err_seq < seq) s->err_seq = seq;
}

/* A picture from ready[] into held[], as dec_callback does it for a synchronous session. */
static void async_hold(struct vdec_session *s, const struct vdec_async_out *out) {
	uint8_t *packed = NULL;
	size_t w = out->w, h = out->h, bytes = 0;
#ifdef VDEC_TIMING
	struct vdec_timing *tm = s->timing && out->slot < s->ntiming ? &s->timing[out->slot] : NULL;
	if (tm) tm->callback = out->callback;
#endif
	if (s->iosurface) {
		if (!w || !h || w > VDEC_MAX_SIDE || h > VDEC_MAX_SIDE || !CVPixelBufferGetIOSurface(out->pb)) {
			async_failed(s, out->seq);
			CVPixelBufferRelease(out->pb);
			return;
		}
		size_t bpc = pb_fourcc(out->pb) == VDEC_FOURCC_P010 ? 2 : 1;
		bytes = bpc * (w * h + chroma_row(w) * ((h + 1) / 2));
	} else {
		packed = frame_pack(out->pb, &w, &h, &bytes);
		CVPixelBufferRelease(out->pb);
		if (!packed) {
			async_failed(s, out->seq);
			return;
		}
	}
#ifdef VDEC_TIMING
	if (tm) tm->copied = mach_absolute_time();
	s->hold_slot = out->slot;
#endif
	s->cur_idr = out->idr;
	held_insert(s, packed, s->iosurface ? out->pb : NULL, bytes, w, h, out->pts);
}

/* Where in ready[] the unit is whose turn it is, with async_mu held; nready if it is not there. */
static size_t async_next(const struct vdec_session *s) {
	size_t i = 0;
	while (i < s->nready && s->ready[i].seq != s->async_next_consume_seq) i++;
	return i;
}

/* Takes that one out, with async_mu held. */
static void async_take(struct vdec_session *s, size_t i) {
	s->nready--;
	memmove(&s->ready[i], &s->ready[i + 1], sizeof(s->ready[0]) * (s->nready - i));
	s->async_next_consume_seq++;
}

/* Main thread: takes every picture whose turn it is and writes the frames whose turn has come. In
 * the order the units were sent in, whatever order VideoToolbox ended them in, and one by one, as a
 * synchronous session does it: the order never depends on how many were ready, or when.
 * While the host takes no more surfaces, what held[] has no room for stays in ready[]: false. */
static bool async_drain_ready(struct vdec_session *s) {
	if (!s->async_mode) return true;
	for (;;) {
		pthread_mutex_lock(&s->async_mu);
		if (s->async_dec_err) async_failed(s, s->async_dec_err);
		s->async_dec_err = 0;
		const size_t at = async_next(s);
		const bool any = at < s->nready;
		const struct vdec_async_out out = any ? s->ready[at] : (struct vdec_async_out){0};
		if (any && !out.pb) async_take(s, at);
		pthread_mutex_unlock(&s->async_mu);
		if (!any) return true;
		if (!out.pb) continue;
		/* Time starts again: what was decoded before is shown before. */
		if (out.idr && s->nheld && s->held[s->nheld - 1].pts > out.pts) held_emit(s, 0);
		if (out.idr && s->nheld && s->held[s->nheld - 1].pts > out.pts) return false;
		if (s->nheld == MAX_HELD) held_emit(s, MAX_HELD - 1);
		if (s->nheld == MAX_HELD) return false;
		/* VideoToolbox's thread only appends, so it is still where it was. */
		pthread_mutex_lock(&s->async_mu);
		async_take(s, at);
		pthread_mutex_unlock(&s->async_mu);
		async_hold(s, &out);
		held_emit(s, s->reorder);
	}
}

/* Returns once VideoToolbox has nothing left of the session. */
static void async_wait(struct vdec_session *s) {
	if (s->dec) VTDecompressionSessionWaitForAsynchronousFrames(s->dec);
	if (!s->async_mode) return;
	/* Every callback has run. A unit still on the list never gets one. */
	struct vdec_async_unit unit;
	pthread_mutex_lock(&s->async_mu);
	for (size_t i = 0; i < MAX_ASYNC_INFLIGHT; i++)
		if (async_unit_end(s, s->async_unit[i].seq, &unit))
			async_put(s, (struct vdec_async_out){ .seq = unit.seq });
	pthread_mutex_unlock(&s->async_mu);
}

static void async_wait_and_drain(struct vdec_session *s) {
	async_wait(s);
	async_drain_ready(s);
}

/* Drops everything on its way through VideoToolbox. */
static void async_drop(struct vdec_session *s) {
	if (s->async_mode) {
		pthread_mutex_lock(&s->async_mu);
		s->async_flushing = true;
		pthread_mutex_unlock(&s->async_mu);
	}
	async_wait(s);
	if (!s->async_mode) return;
	pthread_mutex_lock(&s->async_mu);
	for (size_t i = 0; i < s->nready; i++) CVPixelBufferRelease(s->ready[i].pb);
	s->nready = 0;
	s->async_next_consume_seq = s->async_seq + 1; /* the dropped units left nothing behind */
	s->async_dec_err = 0;
	s->async_flushing = false;
	pthread_mutex_unlock(&s->async_mu);
	s->dec_err = 0;
	s->err_seq = 0;
}

/* Writes what is ready and waits until VideoToolbox may have one more unit and there is a place for
 * its picture. False if there will be none before the guest gives surfaces back (or the frames cannot
 * be written at all): the unit is not taken. */
static bool async_make_room(struct vdec_session *s) {
	if (!s->async_mode) return true;
	for (;;) {
		const bool moving = async_drain_ready(s);
		int waited = 0;
		pthread_mutex_lock(&s->async_mu);
		const size_t units = s->nready + s->async_inflight;
		const bool no_place = units >= MAX_ASYNC_READY || s->nheld + units >= MAX_ASYNC_PICTURES;
		const bool full = no_place || s->async_inflight >= MAX_ASYNC_INFLIGHT;
		if (no_place && !moving) {
			pthread_mutex_unlock(&s->async_mu);
			return false;
		}
		/* A unit whose turn it is may have ended since: then there is nothing to wait for. */
		if (full && (!moving || async_next(s) == s->nready)) {
			const struct timespec most = { .tv_sec = ASYNC_WAIT_MS / 1000,
						       .tv_nsec = ASYNC_WAIT_MS % 1000 * 1000000L };
			waited = pthread_cond_timedwait_relative_np(&s->async_cv, &s->async_mu, &most);
		}
		pthread_mutex_unlock(&s->async_mu);
		if (!full) return true;
		if (waited == ETIMEDOUT) async_wait(s);
	}
}

/* Frames of the session that wait for their turn or are still being decoded. */
static size_t frames_waiting(struct vdec_session *s) {
	size_t n = s->nheld;
	if (s->async_mode) {
		pthread_mutex_lock(&s->async_mu);
		n += s->async_inflight;
		for (size_t i = 0; i < s->nready; i++) n += s->ready[i].pb != NULL;
		pthread_mutex_unlock(&s->async_mu);
	}
	return n;
}

/* Which of an open session's units may decode asynchronously. */
static void async_open(struct vdec_session *s) {
	if (g_vdec_sync || !s->display_order || (s->codec != VDEC_CODEC_H264 && s->codec != VDEC_CODEC_HEVC))
		return;
	if (pthread_mutex_init(&s->async_mu, NULL) != 0) return;
	if (pthread_cond_init(&s->async_cv, NULL) != 0) {
		pthread_mutex_destroy(&s->async_mu);
		return;
	}
	s->async_next_consume_seq = 1; /* async_submit() counts from 1 */
	s->async_sync_init = s->async_mode = true;
}

/* A unit without a picture that no answer is to say: only the log does. */
static void async_forget(struct vdec_session *s) {
	if (log_line())
		fprintf(stderr, "guesthouse-vdec: session %u: unit %llu was not decoded\n", s->id,
			(unsigned long long)s->err_seq);
	s->dec_err = 0;
	s->err_seq = 0;
}

/* A unit that gave no picture makes the answer to a DECODE an ERR, after the frames that could still
 * be written. Not one from before the last IDR or BLA: that one decodes without it, and a guest
 * that is told ERR gives up a stream that has just recovered. While the host takes no more surfaces
 * the answer is that, and a later one says this. */
static void async_report(struct vdec_session *s) {
	if (!s->async_mode || !s->dec_err) return;
	if (s->err_seq < s->last_idr_seq) {
		async_forget(s);
		return;
	}
	if (s->backpressure) return;
	s->dec_err = 0;
	s->err_seq = 0;
	s->send_err = 1;
}

/* A DRAIN has no unit of its own that could have failed, and all frames there are have been written. */
static void async_forgive(struct vdec_session *s) {
	if (s->async_mode && s->dec_err && !s->backpressure) async_forget(s);
}

