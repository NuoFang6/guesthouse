// SPDX-License-Identifier: MIT
// Feed the transform's output to the same header readers as the Mac decoder.
#include <assert.h>
#include <stdio.h>
#include "../../guest/drivers/windows-pvg/ruxnmft/bitstream.h"
#include "../../mac/vdec/vdec_av1.h"
#include "../../mac/vdec/vdec_vp9.h"

static void load(const char *name, uint8_t *bytes, size_t size)
{
	FILE *file = fopen(name, "rb");
	assert(file && fread(bytes, 1, size, file) == size && fgetc(file) == EOF);
	fclose(file);
}

static void vp9(void)
{
	uint8_t clip[177], ten[43];
	load("hidden.vp9", clip, sizeof(clip));
	load("profile2.vp9", ten, sizeof(ten));
	struct video_sequence s = {0};
	struct video_unit u;
	struct vp9_format fmt = {0};
	uint8_t have = 0;
	bool shown;
	assert(vp9_sample(&s, clip, 54, &u) && u.clean && u.show);
	assert(s.width == 128 && s.height == 96 && s.bits == 8);
	assert(vp9_unit_read(u.data, u.len, &fmt, &have, &shown) && shown);
	uint8_t two[112] = {[108] = 0xc1, 54, 54, 0xc1};
	memcpy(two, clip, 54);
	memcpy(two + 54, clip, 54);
	assert(!vp9_sample(&s, two, sizeof(two), &u));
	assert(!vp9_unit_read(two, sizeof(two), &fmt, &have, &shown));
	assert(vp9_sample(&s, clip + 54, 49, &u) && !u.clean && u.show);
	assert(vp9_unit_read(u.data, u.len, &fmt, &have, &shown) && shown);
	assert(vp9_sample(&s, clip + 54, 27, &u) && !u.clean && !u.show);
	assert(vp9_unit_read(u.data, u.len, &fmt, &have, &shown) && !shown);
	assert(vp9_sample(&s, (uint8_t[]){0x8a}, 1, &u) && u.show && !u.clean);
	assert(vp9_unit_read(u.data, u.len, &fmt, &have, &shown) && shown);
	have = 0;
	assert(!vp9_unit_read(u.data, u.len, &fmt, &have, &shown));

	uint8_t scaled[] = {0x86, 0, 0x40, 0x90, 1, 2, 0, 0xbe, 0, 0, 0, 0};
	assert(!vp9_sample(&s, scaled, sizeof(scaled), &u));
	assert(vp9_sample(&s, clip + 119, 58, &u) && s.width == 193 && s.height == 129);
	clip[100] = 255; /* superframe index points past the data */
	assert(!vp9_sample(&s, clip + 54, 49, &u));
	clip[4] = 0x50; /* BT.709 full range */
	assert(vp9_sample(&s, clip, 54, &u) && s.colour.matrix == 1 && s.colour.full);
	assert(vp9_sample(&s, ten, sizeof(ten), &u) && u.clean && s.bits == 10 && !s.colour.full);
	ten[4] |= 0x80;
	assert(!vp9_sample(&s, ten, sizeof(ten), &u)); /* 12 bits */
	uint8_t config[] = {1, 0, 0, 0, 2, 10, 0xa2, 9, 16, 9, 0, 0};
	assert(vp9_config(&s, config, sizeof(config)) && s.colour.transfer == 16);
	config[4] = 1;
	assert(!vp9_config(&s, config, sizeof(config)));
}

static void host_av1(const struct video_unit *u, struct av1_slots *slots, size_t count)
{
	struct av1_sequence q;
	struct av1_obu seq, frames[AV1_MAX_FRAMES];
	assert(av1_unit_read(u->data, u->len, &seq, frames, true) == count);
	assert(av1_sequence_read(seq.payload, seq.payload_len, &q));
	for (size_t i = 0; i < count; ++i) {
		bool shown;
		assert(av1_frame_read(&frames[i], &q, slots, &shown));
		assert(shown == (i + 1 == count && u->show));
	}
}

static void av1(void)
{
	uint8_t clip[265], ten[41], wire[256];
	load("hidden.av1", clip, sizeof(clip));
	load("main10.av1", ten, sizeof(ten));
	struct video_sequence s = {0};
	struct video_unit u;
	struct av1_slots slots = {0};
	uint8_t record[16] = {0x81, 19, 12, 0};
	memcpy(record + 4, clip, 12);
	assert(av1_header(&s, record, sizeof(record)));
	assert(av1_sample(&s, clip + 12, 45, &u, wire, sizeof(wire)) && u.show && u.clean);
	assert(u.len == 57 && !memcmp(wire, clip, 57));
	host_av1(&u, &slots, 1);
	// A redundant extension on either OBU is harmless. Dropping a layer ID is not.
	uint8_t extended[59] = {0x0e, 0};
	memcpy(extended + 2, clip + 1, 11);
	extended[13] = 0x36;
	memcpy(extended + 15, clip + 13, 44);
	assert(av1_header(&s, extended, 13));
	assert(av1_sample(&s, extended, sizeof(extended), &u, wire, sizeof(wire)));
	assert(u.len == 57 && !memcmp(wire, clip, 57));
	for (unsigned bit = 1; bit < 256; bit <<= 1) {
		extended[1] = (uint8_t)bit;
		assert(!av1_header(&s, extended, 13));
		extended[1] = 0;
		extended[14] = (uint8_t)bit;
		assert(!av1_sample(&s, extended, sizeof(extended), &u, wire, sizeof(wire)));
	}
	assert(!av1_header(&s, extended, 1));
	// 1001/60000 seconds per tick, two ticks per picture. Only the player needs this timing.
	uint8_t timed[] = {0x0a, 19, 4, 0, 0, 15, 0xa4, 0, 3, 0xa9, 0x82, 0x80, 0, 4, 0xcc,
			   0xdf, 0xef, 0x9b, 0x5f, 0x70, 0x28};
	assert(av1_header(&s, timed, sizeof(timed)));
	assert(s.av1_len == 12 && !memcmp(s.av1, clip, 12));
	timed[11] |= 0x20; // decoder model present
	assert(!av1_header(&s, timed, sizeof(timed)));
	timed[11] &= ~0x20;
	memset(timed + 2, 0, 5);
	timed[2] = 4;
	assert(!av1_header(&s, timed, sizeof(timed))); // zero tick length
	// Either the last configuration OBU or the last frame can omit its size.
	uint8_t header[11] = {0x08}, frame[44] = {0x30};
	memcpy(header + 1, clip + 2, 10);
	memcpy(frame + 1, clip + 14, 43);
	assert(av1_header(&s, header, sizeof(header)));
	assert(av1_sample(&s, frame, sizeof(frame), &u, wire, 57) && u.show && u.clean);
	assert(u.len == 57 && !memcmp(wire, clip, 57));
	assert(!av1_sample(&s, frame, sizeof(frame), &u, wire, 56));
	assert(!av1_sample(&s, frame, 1, &u, wire, sizeof(wire)));
	assert(av1_sample(&s, clip, 57, &u, wire, sizeof(wire)) && s.av1_separate);
	assert(av1_sample(&s, clip + 223, 42, &u, wire, sizeof(wire)) && !s.av1_separate);
	assert(av1_sample(&s, clip + 235, 30, &u, wire, sizeof(wire)) && !u.clean);
	assert(av1_sample(&s, clip, 12, &u, wire, sizeof(wire)) && !u.len && !u.show);
	assert(av1_sample(&s, clip + 12, 45, &u, wire, sizeof(wire)) && u.show && u.clean);
	assert(u.len == 57 && !memcmp(wire, clip, 57));

	// A delimiter, a sequence, metadata, a split key frame and padding.
	uint8_t split[] = {0x12, 0, 0x0a, 10, 0, 0, 0, 0x99, 0x9b, 0xfd, 0xf3, 0x6b, 0xee, 5,
			   0x2a, 2, 4, 0x80, 0x1a, 10, 0x10, 0, 0x46, 0x90, 0x30, 0, 4, 0x80, 0, 5,
			   0x22, 33, [65] = 0x7a, 0};
	memcpy(split + 32, clip + 24, 33);
	assert(av1_sample(&s, split, sizeof(split), &u, wire, sizeof(wire)) && u.show && u.clean);
	assert(u.len == 59 && !memcmp(wire + 12, split + 18, 47));
	host_av1(&u, &slots, 1);
	assert(!av1_sample(&s, split, 30, &u, wire, sizeof(wire)));
	assert(!av1_sample(&s, split, sizeof(split), &u, wire, 58));

	// No sequence on the later samples. Two hidden frames, one shown, then show slot 2.
	uint8_t group[65];
	memcpy(group, clip + 69, 23);
	memcpy(group + 23, clip + 104, 22);
	memcpy(group + 45, clip + 138, 20);
	assert(av1_sample(&s, group, 45, &u, NULL, VDEC_MAX_AU) && !u.show && u.len == 57);
	assert(av1_sample(&s, group, sizeof(group), &u, NULL, VDEC_MAX_AU) && u.show && u.len == 77);
	assert(!av1_header(&s, group, sizeof(group)));
	assert(av1_sample(&s, group, 45, &u, wire, sizeof(wire)) && !u.show && !u.clean);
	host_av1(&u, &slots, 2);
	assert(av1_sample(&s, group, sizeof(group), &u, wire, sizeof(wire)) && u.show && !u.clean);
	host_av1(&u, &slots, 3);
	uint8_t existing[] = {0x1a, 1, 0xa8};
	assert(av1_sample(&s, existing, sizeof(existing), &u, wire, sizeof(wire)) && u.show && !u.clean);
	host_av1(&u, &slots, 1);
	existing[0] = 0x32;
	assert(!av1_sample(&s, existing, sizeof(existing), &u, wire, sizeof(wire)));
	assert(av1_sample(&s, ten, sizeof(ten), &u, wire, sizeof(wire)) && s.bits == 10);
	host_av1(&u, &slots, 1);

	// SVT-AV1 with initial display delay, full range, explicit colour and film grain.
	uint8_t config[] = {0x81, 0, 12, 0, 0x0a, 14, 2, 0, 0, 5, 0x21, 0xe7, 0xf7, 0xe2,
			    0x57, 0xc8, 0x80, 0x80, 0x80, 0xc6};
	assert(av1_header(&s, config, sizeof(config)) && s.width == 320 && s.height == 192);
	assert(s.colour.full && s.colour.matrix == 1 && s.colour.primaries == 1 && s.colour.transfer == 1);
	assert(s.av1_len == 13 && s.av1[12] == 0xc0); /* film grain flag and trailing one */
	struct av1_sequence q;
	assert(av1_sequence_read(s.av1 + 2, s.av1_len - 2, &q));
	config[1] = 0x20;
	assert(!av1_header(&s, config, sizeof(config)));
	uint8_t huge[] = {0x32, 0x81, 0x80, 0x80, 0x80, 0x10, 0};
	assert(!av1_sample(&s, huge, sizeof(huge), &u, wire, sizeof(wire)));
}

int main(void)
{
	vp9();
	av1();
	puts("Windows VP9 and AV1 samples passed the Mac decoder's header checks.");
	return 0;
}
