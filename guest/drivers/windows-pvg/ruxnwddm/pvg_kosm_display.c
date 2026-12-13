// SPDX-License-Identifier: GPL-2.0-only OR MIT
//
// Kosmodrom direct display (protocol 1.7 K_SHOW and 1.8 K_DISPLAY,
// K_CURSOR, K_UNSHOW, kernel-block mode list): mirrors linux-pvg's
// pvg_kosm_display.c. Negotiated linear scRGB and HDR10 surfaces are shown
// as well as BGRA.

#include "pvg_kosm.h"
#include "kosm_cursor.h"

#define KOSM_CURSOR_GLYPH_BYTES	(KOSM_CURSOR_MOST_SIDE * KOSM_CURSOR_MOST_SIDE * 4u)
#define KOSM_MODES_WAIT_US	100LL

void kosm_display_init(RUXNWDDM_KOSM *kosm)
{
	ULONG features = *(volatile ULONG *)&kosm->dev->caps.features;

	ruxnwddm_lock_init(&kosm->display_lock);
	ruxnwddm_lock_init(&kosm->cursor_lock);
	kosm->display = (features & KOSM_FEATURE_DISPLAY) != 0;
	kosm->display_all = kosm->display && ((features & KOSM_FEATURE_DISPLAY_ALL) != 0);
	kosm->show_refused = *(volatile ULONG64 *)&kosm->kb->show_refused;

	if (kosm->display_all &&
	    !NT_SUCCESS(ruxnwddm_alloc_pages(&kosm->cursor_glyph, KOSM_CURSOR_GLYPH_BYTES)))
		kosm->display_all = FALSE;

	ruxnwddm_record_ulong(L"KosmDisplayCap",
			      kosm->display_all ? 2u : kosm->display ? 1u : 0u);
}

BOOLEAN kosm_display_all(RUXNWDDM_ADAPTER *a)
{
	RUXNWDDM_KOSM *kosm = a ? a->kosm : NULL;

	return kosm && kosm->display_all && !kosm_helper_gone(kosm) &&
	       InterlockedCompareExchange(&kosm->display_taken, 0, 0) != 0;
}

void kosm_display_take(RUXNWDDM_ADAPTER *a)
{
	RUXNWDDM_KOSM *kosm = a ? a->kosm : NULL;
	struct kosm_k_display rec;

	if (!kosm || !kosm->display_all || kosm_helper_gone(kosm))
		return;
	ruxnwddm_lock(&kosm->display_lock);
	if (!kosm->stopping && !kosm_helper_gone(kosm) &&
	    InterlockedCompareExchange(&kosm->display_taken, 0, 0) == 0) {
		RtlZeroMemory(&rec, sizeof(rec));
		rec.hdr = KOSM_HDR(KOSM_OP_K_DISPLAY, KOSM_WORDS(struct kosm_k_display), 0);
		rec.take = 1u;
		if (NT_SUCCESS(kosm_kring_put(kosm, &rec, sizeof(rec)))) {
			InterlockedExchange(&kosm->display_taken, 1);
			InterlockedExchange(&kosm->modes_pending, 1);
			ruxnwddm_record_ulong(L"KosmDisplayTaken", 1u);
			if (a->pvg) {
				struct pvg_cursor *c = &a->pvg->cursor;
				KIRQL irql;

				KeAcquireSpinLock(&c->lock, &irql);
				if (c->w && c->h)
					c->glyph_dirty = TRUE;
				c->show_dirty = TRUE;
				if (c->visible)
					c->pos_dirty = TRUE;
				KeReleaseSpinLock(&c->lock, irql);
			}
		}
	}
	ruxnwddm_unlock(&kosm->display_lock);
}

void kosm_display_release(RUXNWDDM_ADAPTER *a)
{
	RUXNWDDM_KOSM *kosm = a ? a->kosm : NULL;
	struct kosm_k_display rec;

	if (!kosm)
		return;
	ruxnwddm_lock(&kosm->display_lock);
	if (InterlockedExchange(&kosm->display_taken, 0) != 0) {
		if (!kosm_helper_gone(kosm)) {
			RtlZeroMemory(&rec, sizeof(rec));
			rec.hdr = KOSM_HDR(KOSM_OP_K_DISPLAY, KOSM_WORDS(struct kosm_k_display), 0);
			rec.take = 0u;
			(void)kosm_kring_put(kosm, &rec, sizeof(rec));
		}
		ruxnwddm_record_ulong(L"KosmDisplayTaken", 0u);
	}
	ruxnwddm_unlock(&kosm->display_lock);
}

static BOOLEAN display_show_locked(RUXNWDDM_ADAPTER *a, RUXNWDDM_KOSM *kosm, struct pvg_surface *surface)
{
	struct kosm_k_show rec;
	ULONG64 refused, seq;
	ULONG mapping, format;

	if (kosm->stopping || !surface || !kosm_display_all(a))
		return FALSE;

	format = kosm_surface_format(surface);
	if (!format || (format == KOSM_SURFACE_FORMAT_F16 && !kosm_fp16_scanout(a)))
		return FALSE;

	refused = *(volatile ULONG64 *)&kosm->kb->show_refused;
	if (refused != kosm->show_refused) {
		kosm->show_refused = refused;
		kosm_count_add(kosm, &kosm->counts.shows_refused, 1);
	}

	if (!NT_SUCCESS(kosm_surface_mapping(kosm, surface, format, FALSE, &mapping)))
		return FALSE;

	seq = ++kosm->show_seq;
	KeMemoryBarrier();

	RtlZeroMemory(&rec, sizeof(rec));
	rec.hdr = KOSM_HDR(KOSM_OP_K_SHOW, KOSM_WORDS(struct kosm_k_show),
		((format == KOSM_SURFACE_FORMAT_RGB10 || format == KOSM_SURFACE_FORMAT_BGR10) &&
		 a->output_pq) ? KOSM_SHOW_PQ : 0);
	rec.mapping_id = mapping;
	rec.width = surface->width;
	rec.height = surface->height;
	rec.pitch = surface->pitch;
	rec.format = format;
	rec.seq = kosm_u64_make(seq);

	if (!NT_SUCCESS(kosm_kring_put(kosm, &rec, sizeof(rec)))) {
		kosm_count_add(kosm, &kosm->counts.shows_failed, 1);
		return FALSE;
	}
	kosm_count_add(kosm, &kosm->counts.shows, 1);
	kosm_count_add(kosm, &kosm->counts.owned_shows, 1);
	return TRUE;
}

BOOLEAN kosm_display_show(RUXNWDDM_ADAPTER *a, struct pvg_surface *surface)
{
	RUXNWDDM_KOSM *kosm = a ? a->kosm : NULL;
	BOOLEAN shown;

	if (!kosm)
		return FALSE;
	ruxnwddm_lock(&kosm->display_lock);
	shown = display_show_locked(a, kosm, surface);
	ruxnwddm_unlock(&kosm->display_lock);
	return shown;
}

void kosm_display_flush_cursor(RUXNWDDM_ADAPTER *a, RUXNWDDM_PVG *pvg)
{
	RUXNWDDM_KOSM *kosm = a ? a->kosm : NULL;
	struct pvg_cursor *cursor = pvg ? &pvg->cursor : NULL;
	struct kosm_k_cursor rec;
	BOOLEAN glyph_dirty, show_dirty, pos_dirty;
	ULONG w, h;
	KIRQL irql;

	if (!kosm_display_all(a) || !cursor || !kosm->cursor_glyph.va)
		return;

	ruxnwddm_lock(&kosm->cursor_lock);
	KeAcquireSpinLock(&cursor->lock, &irql);
	w = cursor->w;
	h = cursor->h;
	rec = kosm_cursor_record(cursor->visible, cursor->x, cursor->y);
	glyph_dirty = cursor->glyph_dirty && cursor->staging &&
		      kosm_cursor_set_glyph(&rec, w, h, cursor->hot_x, cursor->hot_y,
					    (ULONG64)kosm->cursor_glyph.phys.QuadPart);
	show_dirty = cursor->show_dirty;
	pos_dirty = cursor->pos_dirty;
	if (glyph_dirty) {
		RtlCopyMemory(kosm->cursor_glyph.va, cursor->staging, (SIZE_T)w * h * 4u);
		cursor->glyph_dirty = FALSE;
	}
	cursor->show_dirty = FALSE;
	cursor->pos_dirty = FALSE;
	KeReleaseSpinLock(&cursor->lock, irql);

	if (!glyph_dirty && !show_dirty && !pos_dirty) {
		ruxnwddm_unlock(&kosm->cursor_lock);
		return;
	}

	if (glyph_dirty)
		KeMemoryBarrier();
	if (NT_SUCCESS(kosm_kring_put(kosm, &rec, sizeof(rec))))
		kosm_count_add(kosm, &kosm->counts.cursor_records, 1);
	ruxnwddm_unlock(&kosm->cursor_lock);
}

void kosm_display_poll_modes(RUXNWDDM_ADAPTER *a)
{
	RUXNWDDM_KOSM *kosm = a ? a->kosm : NULL;
	RUXNWDDM_MODE parsed[RUXNWDDM_MAX_MODES];
	ULONG tries, count, i, taken = 0, seq = 0;

	if (!kosm_display_all(a) || !InterlockedExchange(&kosm->modes_pending, 0))
		return;

	for (tries = 0; tries < 4u; tries++) {
		seq = *(volatile ULONG *)&kosm->kb->modes_seq;
		KeMemoryBarrier();
		if (!seq || seq == kosm->modes_seq)
			return;
		if (seq & 1u) {
			LARGE_INTEGER delay;

			delay.QuadPart = -KOSM_MODES_WAIT_US * 10LL;
			KeDelayExecutionThread(KernelMode, FALSE, &delay);
			continue;
		}
		count = *(volatile ULONG *)&kosm->kb->modes_count;
		if (count > KOSM_MODES_MOST)
			count = KOSM_MODES_MOST;
		taken = 0;
		for (i = 0; i < count && taken < RUXNWDDM_MAX_MODES; i++) {
			ULONG64 word = *(volatile ULONG64 *)&kosm->kb->modes[i];
			ULONG w = (ULONG)(word & 0xffffu);
			ULONG h = (ULONG)((word >> 16) & 0xffffu);
			ULONG hz = ruxnwddm_clamp_refresh((ULONG)((word >> 32) & 0xffffu));
			ULONG j;
			BOOLEAN dup = FALSE;

			if (!w || !h || w > RUXNPVG_SURFACE_MAX_SIDE || h > RUXNPVG_SURFACE_MAX_SIDE)
				continue;
			if ((ULONG64)RUXNWDDM_SURFACE_WIDTH(w) * RUXNWDDM_BYTES_PER_PIXEL * h >
			    RUXNPVG_SURFACE_MAX_BYTES)
				continue;
			for (j = 0; j < taken; j++) {
				if (parsed[j].width == w && parsed[j].height == h &&
				    parsed[j].refresh_hz == hz) {
					dup = TRUE;
					break;
				}
			}
			if (dup)
				continue;
			parsed[taken].width = w;
			parsed[taken].height = h;
			parsed[taken].refresh_hz = hz;
			taken++;
		}
		KeMemoryBarrier();
		if (*(volatile ULONG *)&kosm->kb->modes_seq == seq)
			break;
	}
	if (tries == 4u) {
		InterlockedExchange(&kosm->modes_pending, 1);
		return;
	}
	kosm->modes_seq = seq;
	if (!taken)
		return;
	ruxnwddm_modes_update(a, parsed, taken);
	kosm_count_add(kosm, &kosm->counts.mode_lists, 1);
	ruxnwddm_record_ulong(L"KosmModeListCount", taken);
	ruxnwddm_record_ulong(L"KosmFirstModeHz", parsed[0].refresh_hz);
}

void kosm_display_dpc(RUXNWDDM_KOSM *kosm)
{
	ULONG64 shown;

	if (!kosm || !kosm->display)
		return;
	if (kosm->display_all &&
	    InterlockedCompareExchange(&kosm->display_taken, 0, 0) != 0 &&
	    *(volatile ULONG *)&kosm->kb->modes_seq != kosm->modes_seq) {
		InterlockedExchange(&kosm->modes_pending, 1);
		if (kosm->adapter && kosm->adapter->flip.running)
			KeSetEvent(&kosm->adapter->flip.copy_wake, IO_NO_INCREMENT, FALSE);
	}
	shown = *(volatile ULONG64 *)&kosm->kb->shown_seq;
	if (shown > kosm->show_done) {
		kosm->show_done = shown;
		kosm_count_add(kosm, &kosm->counts.shown, 1);
		if (kosm->adapter)
			InterlockedExchange64(&kosm->adapter->flip.last_swap_done_it,
					      (LONG64)KeQueryInterruptTime());
	}
}
