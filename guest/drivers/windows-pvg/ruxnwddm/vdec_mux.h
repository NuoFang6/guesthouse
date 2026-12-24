// SPDX-License-Identifier: MIT
// One exclusive stream. Finish the whole exchange before another caller
// can use it, even when the picture is too big for the requested texture.
#ifndef RUXN_VDEC_MUX_H
#define RUXN_VDEC_MUX_H

#include "vdec_request.h"

#define VIDEO_SESSIONS 16
#define VIDEO_PER_PROCESS 4
#define VIDEO_PROCESS_BYTES (64u << 20)
#define VIDEO_POOL_BYTES (192u << 20)

enum video_copy { VIDEO_COPIED, VIDEO_NO_COPY, VIDEO_FAILED };

struct video_session {
	const void *device, *process;
	uint32_t token, host, width, height;
	uint8_t *data;
	uint32_t capacity, total, used, ready;
	uint32_t surface, ten_bit;
	uint64_t frame_id;
	struct video_target target;
};

struct video_mux {
	struct video_session sessions[VIDEO_SESSIONS];
	uint32_t serial, profiles;
	uint64_t stamp;
	void *io;
	int (*transfer)(void *io, int write, void *data, uint32_t len);
	uint32_t (*receive)(void *io, const uint8_t **data);
	int (*protected_import)(void *io);
	enum video_copy (*copy)(void *io, const struct video_target *target, const struct vdec_surface_meta *meta);
	void *(*alloc)(uint32_t len);
	void (*release)(void *data);
};

enum video_result { VIDEO_OK, VIDEO_INVALID, VIDEO_BUSY, VIDEO_REJECTED, VIDEO_LOST };

static void video_free(struct video_mux *m, struct video_session *s)
{
	if (s->data) m->release(s->data);
	s->data = NULL;
	s->capacity = s->total = s->used = s->ready = 0;
}

static void video_reset(struct video_mux *m)
{
	for (int i = 0; i < VIDEO_SESSIONS; i++) {
		video_free(m, &m->sessions[i]);
		m->sessions[i] = (struct video_session){0};
	}
	m->profiles = 0;
}

static int video_active(const struct video_mux *m)
{
	for (int i = 0; i < VIDEO_SESSIONS; i++)
		if (m->sessions[i].device) return 1;
	return 0;
}

static int video_read(struct video_mux *m, struct vdec_msg_hdr *r)
{
	return m->transfer(m->io, 0, r, sizeof(*r)) && r->magic == VDEC_MAGIC;
}

static int video_close(struct video_mux *m, uint32_t host)
{
	struct vdec_msg_hdr q = { .magic = VDEC_MAGIC, .cmd = VDEC_CMD_CLOSE, .session_id = host }, r;

	return m->transfer(m->io, 1, &q, sizeof(q)) && video_read(m, &r) &&
	       r.session_id == host && !r.payload_len && r.cmd == VDEC_RSP_DONE;
}

static enum video_result video_drop(struct video_mux *m, struct video_session *s)
{
	uint32_t host = s->host;
	video_free(m, s);
	*s = (struct video_session){0};
	return video_close(m, host) ? VIDEO_OK : VIDEO_LOST;
}

static enum video_result video_exit(struct video_mux *m, const void *device)
{
	for (int i = 0; i < VIDEO_SESSIONS; i++)
		if (m->sessions[i].device == device && video_drop(m, &m->sessions[i]) != VIDEO_OK)
			return VIDEO_LOST;
	return VIDEO_OK;
}

// A previous owner may have left even part of a raw picture in the
// ring. We have asked for nothing else, so the reply ends the last read.
static int video_greeting(struct video_mux *m, struct vdec_msg_hdr *r, uint64_t stamp)
{
	uint8_t *tail = (uint8_t *)r;
	uint32_t total = 0, have = 0;
	while (total < (320u << 20)) {
		const uint8_t *bytes;
		uint32_t n = m->receive(m->io, &bytes);
		if (!n || n > 65536) return 0;
		total += n;
		if (n >= sizeof(*r)) {
			memcpy(tail, bytes + n - sizeof(*r), sizeof(*r));
			have = sizeof(*r);
		} else {
			if (have + n > sizeof(*r)) {
				uint32_t skip = have + n - sizeof(*r);
				have -= skip;
				for (uint32_t i = 0; i < have; ++i) tail[i] = tail[i + skip];
			}
			memcpy(tail + have, bytes, n);
			have += n;
		}
		if (have < sizeof(*r) || r->magic != VDEC_MAGIC || r->payload_len) continue;
		if (r->cmd == VDEC_RSP_OK && r->pts_lo == (uint32_t)stamp && r->pts_hi == (uint32_t)(stamp >> 32))
			return 1;
		// Let video_open close a session opened by an older helper.
		if (total == sizeof(*r) && (r->cmd == VDEC_RSP_ERR ||
		    (r->cmd == VDEC_RSP_OK && !(r->extra & VDEC_FEAT_RESET)))) return 1;
	}
	return 0;
}

// The host converts the stamp to signed CMTime. Zero means no stamp.
static uint64_t video_stamp(struct video_mux *m)
{
	m->stamp = (m->stamp + 1) & UINT64_C(0x7fffffffffffffff);
	if (!m->stamp) m->stamp = 1;
	return m->stamp;
}

// Only the first OPEN after acquiring the exclusive handle may reset
// orphaned sessions. Its echoed nonce separates the previous owner's data.
static enum video_result video_open(struct video_mux *m, uint32_t codec, uint32_t w, uint32_t h,
				    int reset, int ten_bit, uint32_t *host, uint32_t *surface)
{
	uint64_t stamp = video_stamp(m);
	struct vdec_msg_hdr q = {
		.magic = VDEC_MAGIC, .cmd = VDEC_CMD_OPEN,
		.session_id = (reset ? VDEC_OPEN_RESET : 0u) | (ten_bit ? VDEC_OPEN_10BIT : 0u),
		.pts_lo = (uint32_t)stamp, .pts_hi = (uint32_t)(stamp >> 32), .w = w, .h = h, .extra = codec,
	}, r;

	if (surface && *surface) q.session_id |= VDEC_OPEN_IOSURFACE;
	if (!m->transfer(m->io, 1, &q, sizeof(q)) ||
	    !(reset ? video_greeting(m, &r, stamp) : video_read(m, &r)) || r.payload_len)
		return VIDEO_LOST;
	if (r.cmd == VDEC_RSP_ERR && !r.session_id) return VIDEO_REJECTED;
	if (r.cmd != VDEC_RSP_OK || !r.session_id || r.w != w || r.h != h) return VIDEO_LOST;
	if (reset && (!(r.extra & VDEC_FEAT_RESET) || r.pts_lo != q.pts_lo || r.pts_hi != q.pts_hi)) {
		if (!(r.extra & VDEC_FEAT_RESET)) video_close(m, r.session_id);
		return VIDEO_LOST;
	}
	// next_sid increases for the life of the helper. A restarted helper
	// can reuse a closed id below all the live ones.
	for (int i = 0; i < VIDEO_SESSIONS; i++)
		if (m->sessions[i].host >= r.session_id) return VIDEO_LOST;
	if ((r.extra & VDEC_FEAT_IOSURFACE) && !(q.session_id & VDEC_OPEN_IOSURFACE)) return VIDEO_LOST;
	if ((r.extra & VDEC_FEAT_10BIT) && !ten_bit) return VIDEO_LOST;
	if (ten_bit && !(r.extra & VDEC_FEAT_10BIT))
		return video_close(m, r.session_id) ? VIDEO_REJECTED : VIDEO_LOST;
	if (surface) *surface = (r.extra & VDEC_FEAT_IOSURFACE) != 0;
	*host = r.session_id;
	return VIDEO_OK;
}

static enum video_result video_probe(struct video_mux *m)
{
	static const uint32_t codecs[] = { VDEC_CODEC_VP9, VDEC_CODEC_AV1, VDEC_CODEC_HEVC };

	// RESET is only for a new owner. To refresh in use, borrow one
	// unused slot without disturbing any decoder.
	unsigned used = 0;
	for (int i = 0; i < VIDEO_SESSIONS; i++) used += m->sessions[i].device != NULL;
	if (used == VIDEO_SESSIONS) return VIDEO_BUSY;
	uint32_t host;
	if (video_open(m, VDEC_CODEC_H264, 1280, 720, !used, 0, &host, NULL) != VIDEO_OK || !video_close(m, host))
		return VIDEO_LOST;
	uint32_t profiles = VIDEO_BIT(VDEC_CODEC_H264);
	for (unsigned i = 0; i < sizeof(codecs) / sizeof(*codecs); ++i) {
		for (int ten = 0; ten < 2; ++ten) {
			enum video_result rc = video_open(m, codecs[i], 1280, 720, 0, ten, &host, NULL);
			if (rc == VIDEO_REJECTED) continue;
			if (rc != VIDEO_OK || !video_close(m, host)) return VIDEO_LOST;
			profiles |= VIDEO_PROFILE_BIT(codecs[i], ten);
		}
	}
	m->profiles = profiles;
	return VIDEO_OK;
}

static enum video_result video_create(struct video_mux *m, const void *device, const void *process,
				      struct video_request *q)
{
	struct video_session *slot = NULL;
	unsigned count = 0;
	uint32_t host, codec = q->codec & VIDEO_CODEC_MASK;
	int ten_bit = (q->codec & VIDEO_CODEC_10BIT) != 0;

	if (!video_size(q->width, q->height) || (q->codec & ~(VIDEO_CODEC_MASK | VIDEO_CODEC_10BIT)) ||
	    codec < VDEC_CODEC_H264 || codec > VDEC_CODEC_AV1 ||
	    (ten_bit && codec == VDEC_CODEC_H264) ||
	    !(m->profiles & VIDEO_PROFILE_BIT(codec, ten_bit)))
		return VIDEO_INVALID;
	for (int i = 0; i < VIDEO_SESSIONS; i++) {
		struct video_session *s = &m->sessions[i];
		if (!s->device) slot = s;
		if (s->process == process) count++;
	}
	if (!slot || count >= VIDEO_PER_PROCESS) return VIDEO_BUSY;
	uint32_t frame_bytes = video_bytes(q->width, q->height, ten_bit);
	uint32_t surface = q->offset == VIDEO_GPU && m->copy && m->protected_import && m->protected_import(m->io);
	if (!surface && (!frame_bytes || frame_bytes > VIDEO_PROCESS_BYTES)) return VIDEO_INVALID;
	enum video_result rc = video_open(m, codec, q->width, q->height, 0, ten_bit, &host, &surface);
	if (rc == VIDEO_REJECTED) m->profiles &= ~VIDEO_PROFILE_BIT(codec, ten_bit);
	if (rc != VIDEO_OK) return rc;
	if (!surface && (!frame_bytes || frame_bytes > VIDEO_PROCESS_BYTES))
		return video_close(m, host) ? VIDEO_INVALID : VIDEO_LOST;
	for (;;) {
		if (!++m->serial) continue;
		int used = 0;
		for (int i = 0; i < VIDEO_SESSIONS; ++i)
			if (m->sessions[i].token == m->serial) used = 1;
		if (!used) break;
	}
	*slot = (struct video_session){ .device = device, .process = process, .token = m->serial,
					.host = host, .width = q->width, .height = q->height,
					.surface = surface, .ten_bit = (uint32_t)ten_bit };
	q->total = surface ? VIDEO_GPU : 0;
	q->token = slot->token;
	return VIDEO_OK;
}

// One allocation holds first the compressed input and then the raw reply.
static int video_reserve(struct video_mux *m, struct video_session *s, uint32_t len)
{
	uint64_t all = len, own = len;
	video_free(m, s);
	if (!len || len > VIDEO_PROCESS_BYTES) return 0;
	for (int i = 0; i < VIDEO_SESSIONS; i++) {
		all += m->sessions[i].capacity;
		if (s->process == m->sessions[i].process) own += m->sessions[i].capacity;
	}
	if (own > VIDEO_PROCESS_BYTES || all > VIDEO_POOL_BYTES) return 0;
	s->data = m->alloc(len);
	if (!s->data) return 0;
	s->capacity = len;
	return 1;
}

// Must match the slots reserved for decoder images in kosm_protocol.h.
#define VIDEO_SURFACE_BASE (0x80000000u | 16000u)
#define VIDEO_SURFACE_SLOTS 32u

static int video_surface_valid(const struct video_session *s, const struct vdec_msg_hdr *r,
			       const struct vdec_surface_meta *v, uint64_t stamp)
{
	uint32_t fourcc = s->ten_bit ? VDEC_FOURCC_P010 : VDEC_FOURCC_NV12;
	uint32_t bpc = s->ten_bit ? 2u : 1u;
	uint32_t depth_flag = s->ten_bit ? 2u : 0u;
	return s->surface && v->frame_id > s->frame_id && v->pts == stamp && v->iosurface_id &&
	       v->surface_handle == r->extra && v->surface_handle - VIDEO_SURFACE_BASE < VIDEO_SURFACE_SLOTS &&
	       v->width && v->height && v->width == r->w && v->height == r->h &&
	       v->width <= s->width && v->height <= s->height && v->fourcc == fourcc &&
	       v->crop_w == v->width && v->crop_h == v->height && !v->status && !v->reserved &&
	       (v->flags & ~1u) == depth_flag && v->y_stride >= v->width * bpc &&
	       v->uv_stride >= ((v->width + 1u) & ~1u) * bpc &&
	       v->y_stride <= 65536 && v->uv_stride <= 65536;
}

static int video_command(struct video_mux *m, struct video_session *s, uint32_t cmd,
			 uint32_t surface, struct vdec_msg_hdr *r)
{
	struct vdec_msg_hdr q = { .magic = VDEC_MAGIC, .cmd = cmd, .session_id = s->host, .extra = surface };
	return m->transfer(m->io, 1, &q, sizeof(q)) && video_read(m, r) && r->session_id == s->host;
}

static enum video_result video_reject(struct video_mux *m, struct video_session *s, const struct vdec_msg_hdr *r)
{
	if (r->payload_len || (r->cmd != VDEC_RSP_DONE && r->cmd != VDEC_RSP_ERR)) return VIDEO_LOST;
	// Unknown session after a helper restart. All host ids can be reused.
	if (r->cmd == VDEC_RSP_ERR && r->extra == 2) return VIDEO_LOST;
	return video_drop(m, s) == VIDEO_OK ? VIDEO_REJECTED : VIDEO_LOST;
}

static enum video_result video_decode(struct video_mux *m, struct video_session *s, struct video_request *q)
{
	uint64_t stamp = video_stamp(m);
	struct vdec_msg_hdr req = {
		.magic = VDEC_MAGIC, .cmd = VDEC_CMD_DECODE, .session_id = s->host, .payload_len = s->total,
		.pts_lo = (uint32_t)stamp, .pts_hi = (uint32_t)(stamp >> 32),
	}, r;
	struct video_target target = s->target;
	s->target = (struct video_target){0};
	if (!m->transfer(m->io, 1, &req, sizeof(req)) || !m->transfer(m->io, 1, s->data, s->total) ||
	    !video_read(m, &r) || r.session_id != s->host)
		return VIDEO_LOST;

	uint32_t surface = 0;
	int copied = 0;
	if (r.cmd == VDEC_RSP_SURFACE) {
		struct vdec_surface_meta v;
		if (r.payload_len != sizeof(v) || r.pts_lo != req.pts_lo || r.pts_hi != req.pts_hi ||
		    !m->transfer(m->io, 0, &v, sizeof(v)) || !video_read(m, &req) ||
		    req.session_id != s->host || req.payload_len) return VIDEO_LOST;
		if (req.cmd != VDEC_RSP_DONE || !video_surface_valid(s, &r, &v, stamp))
			return video_reject(m, s, &req);
		s->frame_id = v.frame_id;
		surface = v.surface_handle;
		enum video_copy result = target.address[0] ? m->copy(m->io, &target, &v) : VIDEO_NO_COPY;
		if (result == VIDEO_FAILED) return VIDEO_LOST;
		if (result == VIDEO_COPIED) {
			q->width = v.width;
			q->height = v.height;
			q->total = 0;
			copied = 1;
		} else {
			uint32_t need = video_bytes(v.width, v.height, s->ten_bit);
			if (!need || need > VIDEO_PROCESS_BYTES) {
				if (!video_command(m, s, VDEC_CMD_FREE_SURFACE, surface, &r) ||
				    r.cmd != VDEC_RSP_DONE || r.payload_len || r.extra != surface)
					return VIDEO_LOST;
				return video_drop(m, s) == VIDEO_OK ? VIDEO_REJECTED : VIDEO_LOST;
			}
			if (!video_command(m, s, VDEC_CMD_READ_SURFACE, surface, &r)) return VIDEO_LOST;
		}
	}
	if (!copied) {
		if (r.cmd != VDEC_RSP_FRAME) return video_reject(m, s, &r);
		uint32_t expected = video_bytes(r.w, r.h, s->ten_bit);
		if (!expected || r.payload_len != expected) return VIDEO_LOST;
		int fits = r.w <= s->width && r.h <= s->height && r.pts_lo == (uint32_t)stamp &&
			   r.pts_hi == (uint32_t)(stamp >> 32);
		if (fits && r.payload_len > s->capacity) fits = video_reserve(m, s, r.payload_len);
		if (!m->transfer(m->io, 0, fits ? s->data : NULL, r.payload_len)) return VIDEO_LOST;
		if (fits) {
			q->width = r.w;
			q->height = r.h;
			q->total = s->ready = r.payload_len;
		}
		if (!video_read(m, &r) || r.session_id != s->host || r.payload_len) return VIDEO_LOST;
		if (!fits || r.cmd != VDEC_RSP_DONE) return video_reject(m, s, &r);
	}
	// The blit has completed, or the fallback has consumed the retained image.
	if (surface && (!video_command(m, s, VDEC_CMD_FREE_SURFACE, surface, &r) ||
	    r.cmd != VDEC_RSP_DONE || r.payload_len || r.extra != surface)) return VIDEO_LOST;
	s->used = s->total = 0;
	return VIDEO_OK;
}

static enum video_result video_call(struct video_mux *m, const void *device, const void *process,
				    struct video_request *q, uint8_t *bytes, uint32_t n)
{
	if (!device || !process || n > VIDEO_CHUNK || (n && !bytes)) return VIDEO_INVALID;
	if (q->op == VIDEO_PROBE && !n) {
		q->codec = m->profiles;
		return VIDEO_OK;
	}
	if (q->op == VIDEO_OPEN && !n) return video_create(m, device, process, q);
	struct video_session *s = NULL;
	for (int i = 0; i < VIDEO_SESSIONS; i++) {
		struct video_session *p = &m->sessions[i];
		if (p->device == device && p->process == process && p->token == q->token) s = p;
	}
	if (!s) return VIDEO_INVALID;
	if (q->op == VIDEO_CLOSE && !n) return video_drop(m, s);
	if (!n) return VIDEO_INVALID;
	if (q->op == VIDEO_TARGET && s->surface && n == sizeof(s->target) && !s->used) {
		memcpy(&s->target, bytes, n);
		return VIDEO_OK;
	}
	if (q->op == VIDEO_PUT) {
		if (q->total > VDEC_MAX_AU || n > q->total || q->offset > q->total - n) return VIDEO_INVALID;
		if (!q->offset) {
			uint32_t size = s->surface ? 0 : video_bytes(s->width, s->height, s->ten_bit);
			if (!video_reserve(m, s, size > q->total ? size : q->total)) return VIDEO_BUSY;
			s->total = q->total;
		}
		if (s->used != q->offset || q->total != s->total) return VIDEO_INVALID;
		memcpy(s->data + s->used, bytes, n);
		s->used += n;
		return s->used == s->total ? video_decode(m, s, q) : VIDEO_OK;
	}
	if (q->op == VIDEO_GET && q->total == s->ready && q->offset == s->used &&
	    n <= s->ready && s->used <= s->ready - n) {
		memcpy(bytes, s->data + s->used, n);
		s->used += n;
		if (s->used == s->ready) video_free(m, s);
		return VIDEO_OK;
	}
	return VIDEO_INVALID;
}

#endif
