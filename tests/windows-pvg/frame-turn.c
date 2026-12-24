// SPDX-License-Identifier: MIT
//
// The frame cap's turns (umd_framecap.c) on a made-up clock in microseconds.

#include <stdio.h>
#include <stdlib.h>

#include "../../guest/drivers/windows-pvg/ruxnwddm/frame_turn.h"

#define PERIOD 16667
#define EARLY (2 * PERIOD)
#define CHECK(what) do { if (!(what)) { printf("frame-turn: line %d: %s\n", __LINE__, #what); exit(1); } } while (0)

struct cap { int64_t now, due, waited; };

static int64_t present(struct cap *c, int64_t early, int64_t late)
{
	int64_t wait = frame_turn_wait(c->now, c->due, early);

	c->now += wait;
	c->waited += wait;
	c->due = frame_turn_next(c->now, c->due, PERIOD, late);
	return wait;
}

// A program that draws for each refresh it can still make.
static int64_t refresh(struct cap *c, int64_t *next, int64_t off, int64_t early)
{
	while (*next * PERIOD + 8000 < c->now) ++*next;
	if (c->now < *next * PERIOD + off) c->now = *next * PERIOD + off;
	++*next;
	return present(c, early, PERIOD);
}

int main(void)
{
	// Once a refresh, up to 8 ms to either side, and every 100th frame 25 ms
	// late, after which it goes on with the next refresh: never held. Held to
	// the exact turn it waits from the first slow frame on.
	struct cap c = { .now = 1000000 }, exact = c;
	int64_t next = 0, exact_next = 0;
	unsigned seed = 1;
	for (int i = 0; i < 100000; i++) {
		seed = seed * 1103515245 + 12345;
		int64_t off = (int64_t)(seed >> 16) % 16001 - 8000 + (i % 100 == 99 ? 25000 : 0);

		CHECK(!refresh(&c, &next, off, EARLY));
		refresh(&exact, &exact_next, off, 0);
	}
	CHECK(exact.waited / 100000 > 4000);

	// 2 ms a frame: one frame a period, evenly, and at most two ahead.
	c = (struct cap){ .now = 1000000 };
	int64_t start = c.now, last = 0;
	for (int i = 0; i < 1000; i++) {
		present(&c, EARLY, PERIOD);
		if (i > 3) CHECK(c.now - last == PERIOD);
		last = c.now;
		CHECK(i + 1 <= (c.now - start) / PERIOD + 3);
		c.now += 2000;
	}

	// After a second's pause three frames go at once, the fourth waits.
	c.now += 1000000;
	for (int i = 0; i < 3; i++) CHECK(!present(&c, EARLY, PERIOD));
	CHECK(present(&c, EARLY, PERIOD) == PERIOD);

	// Direct3D 12: no frame before its turn, and a slow one starts the row again.
	c = (struct cap){ .now = 1000000 };
	present(&c, 0, PERIOD >> 3);
	CHECK(present(&c, 0, PERIOD >> 3) == PERIOD);
	c.now += PERIOD + 3000;
	CHECK(!present(&c, 0, PERIOD >> 3));
	CHECK(present(&c, 0, PERIOD >> 3) == PERIOD);
	puts("frame-turn: ok");
	return 0;
}
