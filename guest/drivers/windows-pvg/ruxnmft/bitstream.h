/* SPDX-License-Identifier: MIT */
/* Media Foundation supplies one time per sample. Keep the last sequence between samples,
 * and send the decoder one unit with at most one shown picture. */
#ifndef RUXNMFT_BITSTREAM_H
#define RUXNMFT_BITSTREAM_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include "vdec_proto.h"

struct video_colour {
	uint8_t primaries, transfer, matrix; /* ISO/IEC 23091-2 */
	bool range_known, full;
};

struct video_sequence {
	struct video_colour colour;
	uint8_t av1[64];
	size_t av1_len;
	bool av1_separate; /* media type or a sequence sample of its own */
	uint32_t width, height, bits;
};

struct video_unit {
	const uint8_t *data;
	size_t len;
	bool clean, show;
};

struct video_bits {
	const uint8_t *bytes;
	size_t pos, end;
	bool bad;
};

static inline uint32_t video_get(struct video_bits *r, unsigned n)
{
	if (n > r->end - r->pos) {
		r->bad = true;
		return 0;
	}
	uint32_t value = 0;
	while (n--) {
		value = (value << 1) | ((r->bytes[r->pos / 8] >> (7 - r->pos % 8)) & 1u);
		++r->pos;
	}
	return value;
}

/* A VP codec configuration record, with or without the vpcC version and flags. */
static inline bool vp9_config(struct video_sequence *s, const uint8_t *p, size_t len)
{
	if (len == 12 && p[0] == 1 && !p[1] && !p[2] && !p[3]) {
		p += 4;
		len -= 4;
	}
	if (len != 8 || p[6] || p[7] || (p[2] & 14) > 2) return false;
	unsigned bits = p[2] >> 4;
	if (!((p[0] == 0 && bits == 8) || (p[0] == 2 && bits == 10))) return false;
	s->colour = (struct video_colour){p[3], p[4], p[5], true, (p[2] & 1) != 0};
	s->bits = bits;
	return true;
}

static inline bool vp9_picture(struct video_sequence *s, const uint8_t *p, size_t len, bool *key, bool *show)
{
	struct video_bits r = {p, 0, len * 8, false};
	if (video_get(&r, 2) != 2 || video_get(&r, 1)) return false; /* profiles 0 and 2 */
	uint32_t bits = video_get(&r, 1) ? 10 : 8;
	if (video_get(&r, 1)) {
		*key = false;
		*show = true;
		return len == 1 && (!s->bits || bits == s->bits);
	}
	*key = !video_get(&r, 1);
	*show = video_get(&r, 1) != 0;
	bool resilient = video_get(&r, 1) != 0;
	bool intra = *key || (!*show && video_get(&r, 1));
	if (!*key && !resilient) video_get(&r, 2);
	if (intra) {
		if (video_get(&r, 24) != 0x498342 || (bits == 10 && video_get(&r, 1))) return false;
		if (*key || bits == 10) {
			static const uint8_t matrix[] = {0, 6, 1, 6, 7, 9};
			uint32_t space = video_get(&r, 3);
			if (space >= sizeof(matrix)) return false;
			uint8_t m = matrix[space];
			s->colour = (struct video_colour){m, m == 9 ? 14 : m, m, true, video_get(&r, 1) != 0};
		}
		if (!*key) video_get(&r, 8);
	} else {
		if (s->bits && s->bits != bits) return false;
		video_get(&r, 20); /* refresh, three references and sign biases */
		for (unsigned i = 0; i < 3; ++i)
			if (video_get(&r, 1)) return !r.bad; /* size from a reference */
	}
	uint32_t w = video_get(&r, 16) + 1;
	uint32_t h = video_get(&r, 16) + 1;
	if (r.bad || w > VDEC_MAX_SIDE || h > VDEC_MAX_SIDE) return false;
	if (!intra && s->width && (s->width != w || s->height != h)) return false;
	s->width = w;
	s->height = h;
	s->bits = bits;
	return true;
}

static inline bool vp9_sample(struct video_sequence *s, const uint8_t *p, size_t len, struct video_unit *u)
{
	if (!len || len > VDEC_MAX_AU) return false;
	*u = (struct video_unit){.data = p, .len = len};
	uint8_t mark = p[len - 1];
	size_t count = (mark & 7) + 1, width = ((mark >> 3) & 3) + 1;
	size_t index = 2 + count * width;
	if ((mark & 0xe0) != 0xc0 || len < index || p[len - index] != mark)
		return vp9_picture(s, p, len, &u->clean, &u->show);

	size_t left = len - index;
	const uint8_t *sizes = p + left + 1;
	for (size_t i = 0; i < count; ++i) {
		size_t n = 0;
		for (size_t j = 0; j < width; ++j) n |= (size_t)*sizes++ << (8 * j);
		bool key;
		if (!n || n > left || u->show || !vp9_picture(s, p, n, &key, &u->show)) return false;
		if (!i) u->clean = key;
		p += n;
		left -= n;
	}
	return !left;
}

/* Copy a field from a bounded sequence header. Removing timing and colour can only shorten it. */
static inline void av1_copy_bits(uint8_t *dst, size_t *at, const uint8_t *src, size_t begin, size_t end)
{
	for (; begin < end; ++begin, ++*at)
		if (src[begin / 8] & (0x80u >> (begin % 8))) dst[*at / 8] |= 0x80u >> (*at % 8);
}

/* Keep the frame syntax, including film grain. Omit timing (sample times come from the player)
 * and make av1C say limited range without a colour description so VideoToolbox keeps the levels. */
static inline bool av1_config(struct video_sequence *s, const uint8_t *p, size_t len)
{
	if (!len || len > sizeof(s->av1) - 2) return false;
	struct video_bits r = {p, 0, len * 8, false};
	if (video_get(&r, 5)) return false; /* Main, moving pictures */
	if (video_get(&r, 1)) {
		if (!video_get(&r, 32) || !video_get(&r, 32)) return false;
		if (video_get(&r, 1)) {
			unsigned zeros = 0;
			while (!video_get(&r, 1))
				if (r.bad || ++zeros > 31) return false;
			video_get(&r, zeros);
		}
		if (video_get(&r, 1)) return false; /* decoder model changes frame headers */
	}
	bool delay = video_get(&r, 1) != 0;
	if (video_get(&r, 17)) return false; /* one operating point, no layers */
	size_t level = r.pos;
	if (video_get(&r, 5) > 7) video_get(&r, 1);
	size_t level_end = r.pos;
	if (delay && video_get(&r, 1)) video_get(&r, 4);
	size_t format = r.pos;
	unsigned wb = video_get(&r, 4) + 1;
	unsigned hb = video_get(&r, 4) + 1;
	s->width = video_get(&r, wb) + 1;
	s->height = video_get(&r, hb) + 1;
	if (s->width > VDEC_MAX_SIDE || s->height > VDEC_MAX_SIDE || video_get(&r, 1)) return false; /* frame IDs */
	video_get(&r, 7);
	bool hints = video_get(&r, 1) != 0;
	if (hints) video_get(&r, 2);
	bool screen = video_get(&r, 1) || video_get(&r, 1);
	if (screen && !video_get(&r, 1)) video_get(&r, 1);
	if (hints) video_get(&r, 3);
	video_get(&r, 3);
	s->bits = video_get(&r, 1) ? 10 : 8;
	if (video_get(&r, 1)) return false; /* monochrome */
	size_t colour = r.pos;
	s->colour = (struct video_colour){.range_known = true};
	if (video_get(&r, 1)) {
		s->colour.primaries = (uint8_t)video_get(&r, 8);
		s->colour.transfer = (uint8_t)video_get(&r, 8);
		s->colour.matrix = (uint8_t)video_get(&r, 8);
		if (!s->colour.matrix) return false; /* identity needs 4:4:4 */
	}
	s->colour.full = video_get(&r, 1) != 0;
	size_t rest = r.pos;
	video_get(&r, 4); /* chroma position, separate UV delta Q, film grain */
	if (!video_get(&r, 1) || r.bad) return false;
	size_t end = r.pos;
	while (r.pos < r.end)
		if (video_get(&r, 1)) return false;

	memset(s->av1, 0, sizeof(s->av1));
	size_t at = 24; /* through operating_point_idc */
	av1_copy_bits(s->av1 + 2, &at, p, level, level_end);
	av1_copy_bits(s->av1 + 2, &at, p, format, colour);
	at += 2;
	av1_copy_bits(s->av1 + 2, &at, p, rest, end);
	s->av1[0] = 0x0a;
	s->av1[1] = (uint8_t)((at + 7) / 8);
	s->av1_len = 2 + s->av1[1];
	return true;
}

/* The last OBU can run to the end of the sample. Always write a size on the wire. */
static inline bool av1_obu(const uint8_t **data, size_t *left, unsigned *type, const uint8_t **payload, size_t *size)
{
	const uint8_t *p = *data;
	size_t n = *left;
	if (!n || (p[0] & 0x81)) return false;
	*type = p[0] >> 3;
	size_t at = 1;
	if (p[0] & 4) {
		if (n < 2 || p[1]) return false; /* no temporal or spatial layers, reserved bits zero */
		++at;
	}
	if (p[0] & 2) {
		uint64_t length = 0;
		for (unsigned i = 0;; ++i) {
			if (i == 8 || at == n) return false;
			length |= (uint64_t)(p[at] & 127) << (7 * i);
			if (!(p[at++] & 128)) break;
		}
		if (length > n - at) return false;
		*size = (size_t)length;
	} else {
		*size = n - at;
	}
	*payload = p + at;
	*data = p + at + *size;
	*left = n - at - *size;
	return true;
}

/* With no destination, check the sample and count its bytes without writing them. */
static inline bool av1_sample(struct video_sequence *s, const uint8_t *p, size_t len, struct video_unit *u,
			      uint8_t *dst, size_t capacity)
{
	if (!len || len > VDEC_MAX_AU) return false;
	if (capacity > VDEC_MAX_AU) capacity = VDEC_MAX_AU;
	*u = (struct video_unit){.data = dst};
	unsigned frames = 0, groups = 0;
	bool sequence = false, tiles = false;
	while (len) {
		unsigned type;
		const uint8_t *payload;
		size_t size;
		if (!av1_obu(&p, &len, &type, &payload, &size)) return false;
		switch (type) {
		case 1: {
			struct video_sequence prev = *s;
			if (frames || sequence || !av1_config(s, payload, size)) return false;
			/* A different in-band sequence supersedes the out-of-band configuration. */
			s->av1_separate = prev.av1_separate && prev.av1_len == s->av1_len &&
				!memcmp(prev.av1, s->av1, s->av1_len);
			sequence = true;
			continue;
		}
		case 2: /* temporal delimiter */
			if (frames || size) return false;
			continue;
		case 5: /* metadata */
		case 15: /* padding */
			continue;
		case 3: /* frame header */
		case 6: /* frame */
			if (!size || !s->av1_len || u->show || (tiles && !groups) || ++frames > 8) return false;
			if (frames == 1) {
				if (s->av1_len > capacity) return false;
				if (dst) memcpy(dst, s->av1, s->av1_len);
				u->len = s->av1_len;
				u->clean = (sequence || s->av1_separate) && (payload[0] >> 4) == 1;
			}
			if (payload[0] & 0x80) {
				if (type != 3 || size != 1 || (payload[0] & 15) != 8) return false;
				u->show = true;
				tiles = false;
			} else {
				u->show = (payload[0] & 0x10) != 0;
				tiles = type == 3;
			}
			groups = 0;
			break;
		case 4: /* tile group */
			if (!tiles || !size || ++groups > 512) return false;
			break;
		default:
			return false;
		}
		if (u->len == capacity) return false;
		if (dst) dst[u->len] = (uint8_t)((type << 3) | 2);
		++u->len;
		size_t n = size;
		do {
			if (u->len == capacity) return false;
			if (dst) dst[u->len] = (uint8_t)((n & 127) | (n > 127 ? 128 : 0));
			++u->len;
			n >>= 7;
		} while (n);
		if (size > capacity - u->len) return false;
		if (dst) memcpy(dst + u->len, payload, size);
		u->len += size;
	}
	if (sequence && !frames) s->av1_separate = true;
	return !tiles || groups;
}

/* Optional av1C followed by configuration OBUs, or just those OBUs. */
static inline bool av1_header(struct video_sequence *s, const uint8_t *p, size_t len)
{
	bool record = len && p[0] == 0x81;
	if (record) {
		if (len < 4 || (p[1] & 0xe0) || (p[2] & 0x3c) != 0x0c || (p[3] & 0xe0)) return false;
		s->bits = (p[2] & 0x40) ? 10 : 8;
		if (len == 4) return true;
		p += 4;
		len -= 4;
	}
	struct video_unit u;
	return av1_sample(s, p, len, &u, NULL, 0) && (record || s->av1_len);
}

#endif
