// SPDX-License-Identifier: MIT
//
// What the frame trace's files share (umd12_trace*.c): a command list's
// record, the resources a frame drew, copied into or sampled, and what a
// pipeline and a root signature were made with. Not for the rest of the
// driver, which sees umd12_trace.h.

#ifndef RUXNWDDM_UMD12_TRACE_INTERNAL_H
#define RUXNWDDM_UMD12_TRACE_INTERNAL_H

#include "umd12_trace.h"

#define TR_TARGETS	48	// resources one list draws or copies into, followed
#define TR_PIPELINES	32	// pipelines one list draws with, whose textures are listed
#define TR_TEXTURES	8	// textures listed per pipeline's pixel stage
#define TR_TABLES	64	// root parameters followed
#define TR_TEXT_MOST	(8u << 20)	// a list's record stops growing here

// Why a resource is in a frame's set.
enum { TR_DRAWN = 1, TR_COPIED = 2, TR_SAMPLED = 4, TR_PRESENTED = 8 };

typedef struct umd12_tr_target {
	UMD12_RESOURCE *r;
	ID3D12Resource *inner;	// what was drawn into: the view's inner resource
	UINT width, height;
	USHORT array, format;
	UCHAR dimension, samples, why, depth;
	UINT draws;
} UMD12_TR_TARGET;

// A pipeline drawn with, and the textures its pixel stage's tables named at
// its first draw in the list.
typedef struct umd12_tr_drawn {
	const void *pso;	// for telling pipelines apart only
	ULONG64 vs, ps;
	UINT textures;
	BOOL unbounded;		// a range of unbounded size was not walked
	UMD12_TR_TARGET texture[TR_TEXTURES];
} UMD12_TR_DRAWN;

struct umd12_tr_list {
	UINT used;
	BOOL overflow;
	LONG window;		// the traced frame it was reset in, 0 if none
	UINT calls;
	BOOL has_present;
	// The state the calls set.
	UMD12_VIEW rt[8];
	UINT rt_count;
	UMD12_VIEW ds;
	UMD12_PIPELINE_STATE *pso;
	UMD12_ROOT_SIGNATURE *rs[2];	// graphics, compute
	UINT64 table[2][TR_TABLES];
	// What its calls drew, copied into and sampled.
	UINT target_count, drawn_count;
	// Reset clears through the counts. Entries are initialized on insertion.
	UMD12_TR_TARGET targets[TR_TARGETS];
	UMD12_TR_DRAWN *drawn;	// only needed by a draw in a traced frame
	char *text;		// the recorded lines, each ending in CR LF
	UINT room;
};

struct umd12_tr_range {
	UINT type, count, base, space, offset;
};

struct umd12_tr_param {
	UINT type, visibility, ranges, first_range;
};

struct umd12_tr_rs {
	ULONG64 hash;
	UINT params;
	struct umd12_tr_param param[TR_TABLES];
	UINT ranges;
	struct umd12_tr_range range[];	// every table's ranges, in order
};

struct umd12_tr_pso {
	BOOL compute;
	ULONG64 rs_hash;
	ULONG64 vs, ps, gs, hs, ds, cs;
	D3D12_RENDER_TARGET_BLEND_DESC blend[8];
	BOOL independent, alpha_to_coverage;
	D3D12_DEPTH_STENCIL_DESC depth;
	UINT samples, topology, targets, cull, fill;
	USHORT rtv[8], dsv;
};

// A line into the list's record (when the list is being traced).
BOOL umd12_tr_recording(const struct umd12_tr_list *t);
void umd12_tr_put(struct umd12_tr_list *t, const char *format, const ULONG64 *args);
#define TR(t, format, ...)	umd12_tr_put(t, format, (const ULONG64[]){ 0, ##__VA_ARGS__ })
// A float as text with three decimals, into buf (16 bytes).
const char *umd12_tr_milli(char *buf, FLOAT f);
// "res X inner Y WxH fmt F view fmt G mip M slice S" into out.
void umd12_tr_say_view(char *out, UINT size, const UMD12_VIEW *v);
void umd12_tr_say_resource(char *out, UINT size, const UMD12_RESOURCE *r);
// A resource added to a set (or its entry's draws and reasons grown).
UMD12_TR_TARGET *umd12_tr_target_add(UMD12_TR_TARGET *set, UINT *count, UINT room, UMD12_RESOURCE *r,
				     ID3D12Resource *inner, UINT why);
// A pipeline's description in one line.
void umd12_tr_say_pso(char *out, UINT size, const struct umd12_tr_pso *p);

// umd12_trace_read.c: the frame's resources read back after it.
void umd12_tr_read_record(UMD12_DEVICE *dev, UMD12_COMMAND_QUEUE *q, LONG frame, const UMD12_TR_TARGET *targets,
			  UINT count, const UMD12_TR_DRAWN *drawn, UINT drawn_count);
void umd12_tr_read_finish(void);

// winemetal's trace of the frame (every drop and refusal, not only the first).
void umd12_tr_winemetal(BOOL on);

#endif
