// SPDX-License-Identifier: MIT
//
// The frame cap's arithmetic (umd_framecap.c), in ticks of any clock and apart
// from Windows for tests/windows-pvg/frame-turn.c.

#ifndef RUXNWDDM_FRAME_TURN_H
#define RUXNWDDM_FRAME_TURN_H

#include <stdint.h>

// How long a present at `now` waits when its turn is at `due` (0: the first)
// and it may go up to `early` before it.
static inline int64_t frame_turn_wait(int64_t now, int64_t due, int64_t early)
{
	return due && now < due - early ? due - early - now : 0;
}

// The turn after a present that went at `now`. One up to `late` behind keeps
// its place in the row; the row starts again after a longer gap.
static inline int64_t frame_turn_next(int64_t now, int64_t due, int64_t period, int64_t late)
{
	return !due || now - due >= late ? now + period : due + period;
}

#endif
