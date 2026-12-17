// SPDX-License-Identifier: MIT
//
// What the parts of winemetal share: the constants, the object table and
// its kinds, and the helpers each part calls in another. Not for anything
// outside winemetal.dll.

#ifndef WM_INTERNAL_H
#define WM_INTERNAL_H

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <winioctl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>

#define WINEMETAL_API __declspec(dllexport)
#define WIN_EXPORT
#include "winemetal.h"
#include "airconv_public.h"
#include "winemetal_pvg.h"
#include "pvg_kmt.h"
#include "wm_kosm.h"

#ifdef _WIN64
#define MOST_OBJECTS 262144
#else
#define MOST_OBJECTS 65536
#endif
// Handles only the work of a frame takes (command buffers, encoders, pools,
// strings): a resource or state is refused while fewer than this many are
// left, so a draw never finds the table full (run rn83: the table filled
// with textures and the next frame's command buffers had no handle, which
// drew nothing and read back a wrong colour).
#define HANDLES_KEPT_FOR_WORK 1024

#define CALLED()                                         \
	do {                                             \
		static LONG once;                        \
		if (wm_first_call(&once))                \
			pvg_log("called: %s", __func__); \
	} while (0)

// ---------------------------------------------------------------------
// Objects. A handle is an index into this table, used again once the
// object's last reference has gone.

enum kind {
	K_FREE,
	K_DEVICE,
	K_ARRAY,
	K_STRING,
	K_POOL,
	K_ERROR,
	K_QUEUE,
	K_COMMAND_BUFFER,
	K_ENCODER,
	K_BUFFER,
	K_TEXTURE,
	K_DATA,
	K_LIBRARY,
	K_FUNCTION,
	K_RENDER_PIPELINE,
	K_COMPUTE_PIPELINE,
	K_DEPTH_STENCIL,
	K_SAMPLER,
	K_EVENT,
	K_FENCE,
	K_LISTENER,
	K_PLACEHOLDER,
	K_HEAP,
	K_RESIDENCY_SET,
	K_COUNTER_HEAP,
};

struct object {
	enum kind kind;
	LONG references;
	union {
		struct { char *text; } string;
		struct { obj_handle_t first; uint64_t count; } array;
		struct { obj_handle_t *held; unsigned count, room; obj_handle_t outer; } pool;
		struct { const void *data; uint64_t length; } data;
		char placeholder_name[48];
		struct wm_kosm_obj kosm;
		struct wm_kosm_cb *kosm_cb;
		struct wm_kosm_enc *kosm_enc;
	} u;
};

extern CRITICAL_SECTION lock;
#ifdef WM_LOCK_TIMES
// A diagnostic build: who held the lock for 2 ms or more (wm_gaps.c).
void wm_lock_enter(CRITICAL_SECTION *l);
void wm_lock_leave(CRITICAL_SECTION *l, const char *who);
#define EnterCriticalSection(l) wm_lock_enter(l)
#define LeaveCriticalSection(l) wm_lock_leave(l, __func__)
#endif
// wm_trace.c: the driver's frame trace (every FAILED line of the frame).
bool wm_tracing(void);
void wm_trace_say(const char *kind, const char *what);
extern struct object objects[MOST_OBJECTS];
extern unsigned object_count;
obj_handle_t new_object(enum kind kind);
struct object *get(obj_handle_t handle, enum kind kind);
obj_handle_t new_string(const char *text);
void set_error(obj_handle_t *out, const char *text);
void autorelease(obj_handle_t h);
// wm_pipelines.c: a persistent compute dispatch's thread groups are held to
// this many (RUXN_PERSISTENT_GROUPS).
uint32_t wm_persistent_max_groups(void);

#endif
