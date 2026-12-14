// SPDX-License-Identifier: GPL-2.0-only OR MIT
//
// Blt presents: a windowed swap chain of the older model presents by a
// blt from the program's back buffer into the compositor's surface for the
// window. The graphics kernel names that surface only here, in the
// present's allocation list, and the user-mode driver is not told it (run
// rn43: "first present1: destination 0, flags Blt"). This driver copies
// nothing itself: it notes, for the presenting process and its back
// buffer's surface, which surface the blt went to, and the user-mode
// driver asks for it (RUXNWDDM_ESCAPE_BLT_DEST). An exported destination
// permits a GPU copy before the next present. For a standard CPU target,
// report the target kind and dimensions without exporting a token.

#include "ruxnwddm.h"

void ruxnwddm_blt_init(RUXNWDDM_ADAPTER *a)
{
	KeInitializeSpinLock(&a->blt_dests.lock);
}

// From the present DDI, in the presenting process.
void ruxnwddm_blt_note(RUXNWDDM_ADAPTER *a, const RUXNWDDM_ALLOCATION *src, const RUXNWDDM_ALLOCATION *dst,
		       const RECT *src_rect, const RECT *dst_rect)
{
	RUXNWDDM_BLT_DESTS *t = &a->blt_dests;
	ULONG process = HandleToULong(PsGetCurrentProcessId());
	RUXNWDDM_BLT_DEST *d = NULL;
	KIRQL irql;
	UINT i;

	if (!src || !dst)
		return;
	// What a blt's two ends are, the first few times (run rn48: no
	// destination reached the user-mode driver, so one end has no surface).
	if (InterlockedIncrement(&t->noted) <= 4) {
		ruxnwddm_record_ulong64(L"BltSrcInfo", (ULONG64)src->info.kind << 48 | (ULONG64)src->info.flags << 32 |
							      src->info.format);
		ruxnwddm_record_ulong64(L"BltDstInfo", (ULONG64)dst->info.kind << 48 | (ULONG64)dst->info.flags << 32 |
							      dst->info.format);
		ruxnwddm_record_ulong64(L"BltDstSize", (ULONG64)dst->info.width << 32 | dst->info.height);
		ruxnwddm_record_ulong(L"BltDstMagic", dst->info.magic);
	}
	if (src->info.flags & RUXNWDDM_ALLOC_SURFACE) {
		static volatile LONG app_noted;

		if (InterlockedIncrement(&app_noted) <= 4) {
			ruxnwddm_record_ulong(L"BltAppProcess", process);
			ruxnwddm_record_ulong(L"BltAppSrcProcess", src->maker_process);
			ruxnwddm_record_ulong(L"BltAppSrcFlags", src->info.flags);
			ruxnwddm_record_ulong(L"BltAppDstFlags", dst->info.flags);
			ruxnwddm_record_ulong64(L"BltAppDstSize",
						(ULONG64)dst->info.width << 32 | dst->info.height);
			ruxnwddm_record_ulong64(L"BltAppSrcToken", src->info.surface_token);
			ruxnwddm_record_ulong64(L"BltAppDstToken", dst->info.surface_token);
		}
	}
	if (!(src->info.flags & RUXNWDDM_ALLOC_SURFACE) ||
	    (!(dst->info.flags & RUXNWDDM_ALLOC_SURFACE) && dst->info.flags != RUXNWDDM_ALLOC_CPU_READ))
		return;
	KeAcquireSpinLock(&t->lock, &irql);
	for (i = 0; i < RUXNWDDM_BLT_DEST_COUNT; i++)
		if (t->dest[i].process == process && t->dest[i].src_token == src->info.surface_token)
			d = &t->dest[i];
	if (!d) {
		d = &t->dest[t->next];
		t->next = (t->next + 1) % RUXNWDDM_BLT_DEST_COUNT;
		RtlZeroMemory(d, sizeof(*d));
		d->process = process;
		d->src_token = src->info.surface_token;
	}
	d->cpu_read = dst->info.flags == RUXNWDDM_ALLOC_CPU_READ;
	d->dst_token = d->cpu_read ? 0 : dst->info.surface_token;
	d->width = dst->info.width;
	d->height = dst->info.height;
	d->format = dst->info.format;
	if (src_rect) {
		d->src_left = src_rect->left;
		d->src_top = src_rect->top;
		d->src_right = src_rect->right;
		d->src_bottom = src_rect->bottom;
	} else {
		d->src_left = d->src_top = d->src_right = d->src_bottom = 0;
	}
	if (dst_rect) {
		d->dst_left = dst_rect->left;
		d->dst_top = dst_rect->top;
		d->dst_right = dst_rect->right;
		d->dst_bottom = dst_rect->bottom;
	} else {
		d->dst_left = d->dst_top = d->dst_right = d->dst_bottom = 0;
	}
	d->presents++;
	KeReleaseSpinLock(&t->lock, irql);
}

// The escape: only the asking process's own entries are answered.
NTSTATUS ruxnwddm_blt_dest(RUXNWDDM_ADAPTER *a, struct ruxnwddm_escape_blt_dest *q)
{
	RUXNWDDM_BLT_DESTS *t = &a->blt_dests;
	ULONG process = HandleToULong(PsGetCurrentProcessId());
	KIRQL irql;
	UINT i;

	q->cpu_read = 0;
	q->dst_token = 0;
	q->width = q->height = q->format = 0;
	q->src_left = q->src_top = q->src_right = q->src_bottom = 0;
	q->dst_left = q->dst_top = q->dst_right = q->dst_bottom = 0;
	KeAcquireSpinLock(&t->lock, &irql);
	for (i = 0; i < RUXNWDDM_BLT_DEST_COUNT; i++) {
		const RUXNWDDM_BLT_DEST *d = &t->dest[i];

		if (d->process == process && d->src_token == q->src_token && q->src_token) {
			q->cpu_read = d->cpu_read;
			q->dst_token = d->dst_token;
			q->width = d->width;
			q->height = d->height;
			q->format = d->format;
			q->src_left = d->src_left;
			q->src_top = d->src_top;
			q->src_right = d->src_right;
			q->src_bottom = d->src_bottom;
			q->dst_left = d->dst_left;
			q->dst_top = d->dst_top;
			q->dst_right = d->dst_right;
			q->dst_bottom = d->dst_bottom;
		}
	}
	KeReleaseSpinLock(&t->lock, irql);
	return STATUS_SUCCESS;
}
