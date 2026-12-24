/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
/* What of an AV1 unit has to be known before VideoToolbox sees it: its frames, the picture sizes they
 * ask for, and whether their references are there. Only what vdec_proto.h allows in a unit is taken;
 * a header that says anything beyond that is refused, not skipped. */
#ifndef GUESTHOUSE_VDEC_AV1_H
#define GUESTHOUSE_VDEC_AV1_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

#define AV1_MAX_FRAMES 8
#define AV1_MAX_SEQUENCE 64 /* bytes, the OBU with its header */

struct av1_bits {
	const uint8_t *b;
	size_t len, pos;
	bool bad;
};

/* A sequence header: what a decoder is made for, and what a frame header is read with. */
struct av1_sequence {
	uint32_t bits, max_w, max_h, level, tier;
	uint32_t w_bits, h_bits, hint_bits;
	bool screen_choice, integer_choice; /* a frame says these itself */
	bool screen;
};

struct av1_slots {
	uint8_t have, showable, key; /* one bit per reference slot */
};

struct av1_obu {
	uint32_t type;
	const uint8_t *whole, *payload; /* with its header, and without */
	size_t whole_len, payload_len;
};

static uint32_t av1_u(struct av1_bits *r, unsigned n) {
	uint32_t v = 0;
	while (n--) {
		if (r->pos >= r->len * 8) {
			r->bad = true;
			return 0;
		}
		v = (v << 1) | ((r->b[r->pos >> 3] >> (7 - (r->pos & 7))) & 1u);
		r->pos++;
	}
	return v;
}

/* The OBU at the start of the bytes. Layers have an extension to its header, and are refused. */
static bool av1_obu_read(const uint8_t *buf, size_t len, struct av1_obu *o) {
	if (len < 2 || (buf[0] & 0x87) != 2) return false; /* forbidden, extension, reserved: 0; has a size */
	size_t size = 0, at = 1;
	for (unsigned i = 0;; i++) {
		if (i == 5 || at == len) return false;
		size |= (size_t)(buf[at] & 0x7f) << (7 * i);
		if (!(buf[at++] & 0x80)) break;
	}
	if (size == 0 || size > len - at) return false;
	*o = (struct av1_obu){
		.type = buf[0] >> 3, .whole = buf, .payload = buf + at, .whole_len = at + size, .payload_len = size,
	};
	return true;
}

/* false: not a sequence this decoder takes: profile 0 with 8 or 10 bits and colour, one operating
 * point, and neither timing nor frame numbers, which a unit has no use for. */
static bool av1_sequence_read(const uint8_t *buf, size_t len, struct av1_sequence *s) {
	struct av1_bits r = { .b = buf, .len = len };
	*s = (struct av1_sequence){ .bits = 8 };
	/* Profile; still picture and its short header; timing, delay; operating points and layers. */
	if (av1_u(&r, 3) || av1_u(&r, 2) || av1_u(&r, 2) || av1_u(&r, 5) || av1_u(&r, 12)) return false;
	s->level = av1_u(&r, 5);
	if (s->level > 7) s->tier = av1_u(&r, 1);
	s->w_bits = av1_u(&r, 4) + 1;
	s->h_bits = av1_u(&r, 4) + 1;
	s->max_w = av1_u(&r, s->w_bits) + 1;
	s->max_h = av1_u(&r, s->h_bits) + 1;
	if (av1_u(&r, 1)) return false; /* frame numbers */
	av1_u(&r, 7);                   /* superblock size, tools */
	if (av1_u(&r, 1)) {             /* order hints */
		av1_u(&r, 2);
		s->hint_bits = 1;
	}
	s->screen_choice = av1_u(&r, 1);
	s->screen = s->screen_choice || av1_u(&r, 1);
	if (s->screen) {
		s->integer_choice = av1_u(&r, 1);
		if (!s->integer_choice) av1_u(&r, 1);
	}
	if (s->hint_bits) s->hint_bits = av1_u(&r, 3) + 1;
	av1_u(&r, 3); /* super-resolution, CDEF, restoration */
	if (av1_u(&r, 1)) s->bits = 10;
	if (av1_u(&r, 1)) return false; /* no colour */
	/* A description of the colours, or full range, would have VideoToolbox convert the samples. */
	if (av1_u(&r, 2)) return false;
	av1_u(&r, 4); /* chroma position, separate UV delta Q, film grain */
	if (!av1_u(&r, 1)) return false;
	while (r.pos < len * 8)
		if (av1_u(&r, 1)) return false;
	return !r.bad;
}

/* A shown key frame replaces all references. Showing a hidden key frame does so too. */
static bool av1_frame_read(const struct av1_obu *f, const struct av1_sequence *s,
			   struct av1_slots *slots, bool *shown) {
	struct av1_bits r = { .b = f->payload, .len = f->payload_len };
	if (av1_u(&r, 1)) {
		if (!shown || f->type != 3 || r.len != 1 || (r.b[0] & 15u) != 8) return false;
		const uint8_t slot = (uint8_t)(1u << av1_u(&r, 3));
		if (!(slots->showable & slot)) return false;
		if (slots->key & slot) *slots = (struct av1_slots){ .have = 0xff, .key = 0xff };
		*shown = true;
		return true;
	}
	const uint32_t type = av1_u(&r, 2);
	const bool intra = type == 0 || type == 2, show = av1_u(&r, 1);
	const bool all = type == 3 || (type == 0 && show);
	const bool showable = show ? type != 0 : av1_u(&r, 1);
	if (shown) *shown = show;
	const bool resilient = all || av1_u(&r, 1);
	av1_u(&r, 1);
	const bool screen = s->screen_choice ? av1_u(&r, 1) : s->screen;
	if (screen && s->integer_choice) av1_u(&r, 1);
	const bool sized = type == 3 || av1_u(&r, 1);
	av1_u(&r, s->hint_bits);
	if (!intra && !resilient) av1_u(&r, 3);
	const uint8_t refresh = all ? 0xff : (uint8_t)av1_u(&r, 8);
	if (type == 2 && refresh == 0xff) return false;
	if ((!intra || refresh != 0xff) && resilient && s->hint_bits)
		for (int i = 0; i < 8; i++) av1_u(&r, s->hint_bits);
	bool from_ref = false;
	if (!intra) {
		if (s->hint_bits && av1_u(&r, 1)) {
			/* Short signalling chooses the other five by order hint. */
			if (!shown || slots->have != 0xff) return false;
			av1_u(&r, 6);
		} else {
			uint8_t refs = 0;
			for (int i = 0; i < 7; i++) refs |= (uint8_t)(1u << av1_u(&r, 3));
			if ((slots->have & refs) != refs) return false;
		}
		if (sized && !resilient)
			for (int i = 0; i < 7 && !from_ref; i++) from_ref = av1_u(&r, 1);
		if (from_ref && !shown) return false;
	}
	if (sized && !from_ref && (av1_u(&r, s->w_bits) >= s->max_w || av1_u(&r, s->h_bits) >= s->max_h))
		return false;
	slots->have |= refresh;
	slots->key = (slots->key & ~refresh) | (type == 0 ? refresh : 0);
	slots->showable = (slots->showable & ~refresh) | (showable ? refresh : 0);
	return !r.bad;
}

/* Keep separate tile groups with their frame header. Never hand VideoToolbox another header as
 * part of the tiles: each frame has to pass the size and reference checks above. */
static size_t av1_unit_read(const uint8_t *buf, size_t len, struct av1_obu *sequence,
			    struct av1_obu frames[AV1_MAX_FRAMES], bool temporal) {
	size_t n = 0, groups = 0;
	if (!av1_obu_read(buf, len, sequence) || sequence->type != 1 || sequence->whole_len > AV1_MAX_SEQUENCE) return 0;
	bool tiles = false;
	for (size_t at = sequence->whole_len; at < len;) {
		struct av1_obu obu;
		if (!av1_obu_read(buf + at, len - at, &obu)) return 0;
		at += obu.whole_len;
		if (obu.type == 4 && tiles) {
			if (++groups > 512) return 0;
			frames[n - 1].whole_len += obu.whole_len;
			continue;
		}
		if (n == AV1_MAX_FRAMES || (tiles && !groups)) return 0;
		if (obu.type != 6 && !(temporal && obu.type == 3)) return 0;
		tiles = obu.type == 3 && !(obu.payload[0] & 0x80);
		groups = 0;
		frames[n++] = obu;
	}
	return tiles && !groups ? 0 : n;
}

#endif
