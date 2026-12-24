/* SPDX-License-Identifier: MIT */
/* Shared by the VA-API and DXVA picture writers. */
#ifndef KOSM_VDEC_WRITER_H
#define KOSM_VDEC_WRITER_H

#ifndef BS_REALLOC
#define BS_REALLOC realloc
#define BS_FREE free
#endif

struct bs_writer {
	uint8_t *buf;
	size_t len;
	size_t cap;
	uint8_t cur_byte;
	int bit_pos; /* 0..7 bits currently placed in cur_byte */
	bool oom;
};

static void bs_init(struct bs_writer *w) {
	memset(w, 0, sizeof(*w));
}

static void bs_free(struct bs_writer *w) {
	BS_FREE(w->buf);
	memset(w, 0, sizeof(*w));
}

static bool bs_reserve(struct bs_writer *w, size_t extra) {
	if (w->oom || extra > SIZE_MAX / 2 || w->len > SIZE_MAX / 2 - extra) {
		w->oom = true;
		return false;
	}
	if (w->len + extra <= w->cap) return true;
	size_t next = w->cap ? w->cap * 2 : 1024;
	while (next < w->len + extra) next *= 2;
	uint8_t *p = BS_REALLOC(w->buf, next);
	if (!p) {
		w->oom = true;
		return false;
	}
	w->buf = p;
	w->cap = next;
	return true;
}

static void bs_put_raw_bytes(struct bs_writer *w, const uint8_t *data, size_t n) {
	if (!n || !bs_reserve(w, n)) return;
	memcpy(w->buf + w->len, data, n);
	w->len += n;
}

static void bs_put_bit(struct bs_writer *w, uint32_t bit) {
	w->cur_byte = (uint8_t)((w->cur_byte << 1) | (bit & 1u));
	w->bit_pos++;
	if (w->bit_pos == 8) {
		if (bs_reserve(w, 1)) w->buf[w->len++] = w->cur_byte;
		w->cur_byte = 0;
		w->bit_pos = 0;
	}
}

static void bs_put_bits(struct bs_writer *w, int nbits, uint32_t val) {
	for (int i = nbits - 1; i >= 0; i--)
		bs_put_bit(w, (val >> i) & 1u);
}

static void bs_put_byte(struct bs_writer *w, uint8_t byte) {
	if (w->bit_pos == 0) bs_put_raw_bytes(w, &byte, 1);
	else bs_put_bits(w, 8, byte);
}

static void bs_put_rbsp_trailing(struct bs_writer *w) {
	bs_put_bit(w, 1);
	while (w->bit_pos != 0) bs_put_bit(w, 0);
}

#endif
