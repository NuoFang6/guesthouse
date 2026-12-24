// SPDX-License-Identifier: MIT
//
// A frame cap, on by default (umd_framecap.c): a present that asks for no vertical
// sync waits for its turn at the cap's rate, so a program does not draw
// frames the display never shows.

#ifndef RUXNWDDM_UMD_FRAMECAP_H
#define RUXNWDDM_UMD_FRAMECAP_H

#include <windows.h>

// One a presenting device (Direct3D 11) or queue (Direct3D 12).
struct umd_frame_cap {
	SRWLOCK lock;	// serializes next, timer, owed, and interval across threads (SRWLOCK_INIT == 0)
	LONGLONG next;	// QPC ticks: when the next present may go; 0 before the first
	HANDLE timer;	// a high-resolution waitable timer, made at the first wait
	LONG owed;	// D3D12: a present went out, its wait is still due
	UINT interval;	// that present's flip interval
};

// flip_interval is the present's DXGI_DDI_FLIP_INTERVAL_TYPE, turn the swap
// chain's next turn (NULL: the device's own).
void umd_frame_cap_wait(struct umd_frame_cap *cap, LONGLONG *turn, UINT flip_interval);
void umd_frame_cap_owe(struct umd_frame_cap *cap, UINT flip_interval);
void umd_frame_cap_turn(struct umd_frame_cap *cap);
void umd_frame_cap_end(struct umd_frame_cap *cap);

#endif
