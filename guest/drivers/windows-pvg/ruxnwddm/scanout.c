// SPDX-License-Identifier: GPL-2.0-only OR MIT
//
// The firmware's framebuffer, in reserved guest memory, which the device
// shows on its own until the driver takes the display and again at a
// bugcheck: it is mapped here for the bugcheck screen (present.c), and its
// size is the mode offered until the display names its own.
//
// The device's framebuffer bank on BAR 4 (adapter.c) names its first page
// and its mode. Windows may hand a framebuffer over as well (the POST
// display), but in a guest with several adapters that one may be another
// adapter's, so only the bank is believed.

#include "ruxnwddm.h"

#define EFB_WIDTH(mode)		((mode) & 0xffff)
#define EFB_HEIGHT(mode)	((mode) >> 16)

static BOOLEAN post_usable(const RUXNWDDM_ADAPTER *a)
{
	const DXGK_DISPLAY_INFORMATION *p = &a->post;

	return NT_SUCCESS(a->post_status) && p->Width && p->Height &&
	       p->Pitch >= p->Width * RUXNWDDM_BYTES_PER_PIXEL && p->PhysicAddress.QuadPart &&
	       (p->ColorFormat == D3DDDIFMT_X8R8G8B8 || p->ColorFormat == D3DDDIFMT_A8R8G8B8);
}

static BOOLEAN efb_usable(const RUXNWDDM_ADAPTER *a)
{
	ULONG width = EFB_WIDTH(a->efb_mode), height = EFB_HEIGHT(a->efb_mode);

	return a->efb_page && width && height && a->efb_depth == RUXNWDDM_BITS_PER_PIXEL &&
	       (ULONG64)width * height * RUXNWDDM_BYTES_PER_PIXEL <= a->efb_bytes;
}

static void choose(RUXNWDDM_ADAPTER *a)
{
	RUXNWDDM_SCANOUT *s = &a->scanout;

	if (efb_usable(a)) {
		s->kind = RUXNWDDM_SCANOUT_EFB;
		s->phys.QuadPart = (LONGLONG)a->efb_page << RUXNWDDM_PAGE_SHIFT;
		s->width = EFB_WIDTH(a->efb_mode);
		s->height = EFB_HEIGHT(a->efb_mode);
		s->pitch = s->width * RUXNWDDM_BYTES_PER_PIXEL;
	} else {
		s->kind = RUXNWDDM_SCANOUT_NONE;
		return;
	}
	// The firmware's pixels are blue, green, red and a spare byte in memory,
	// which is what Windows calls X8R8G8B8.
	s->format = D3DDDIFMT_X8R8G8B8;
	s->bytes = ROUND_TO_PAGES((SIZE_T)s->pitch * s->height);
}

NTSTATUS ruxnwddm_scanout_open(RUXNWDDM_ADAPTER *a)
{
	RUXNWDDM_SCANOUT *s = &a->scanout;

	ruxnwddm_scanout_close(a);
	choose(a);
	ruxnwddm_record_ulong(L"ScanoutKind", s->kind);
	// Whether what Windows handed over is the early framebuffer itself.
	ruxnwddm_record_ulong(L"PostIsEfb", post_usable(a) && efb_usable(a) &&
			      (ULONG64)a->post.PhysicAddress.QuadPart ==
			      (ULONG64)a->efb_page << RUXNWDDM_PAGE_SHIFT);
	if (s->kind == RUXNWDDM_SCANOUT_NONE)
		return STATUS_GRAPHICS_NO_DISPLAY_MODE_MANAGEMENT_SUPPORT;

	s->va = MmMapIoSpaceEx(s->phys, s->bytes, PAGE_READWRITE | PAGE_WRITECOMBINE);
	if (!s->va) {
		s->kind = RUXNWDDM_SCANOUT_NONE;
		return STATUS_INSUFFICIENT_RESOURCES;
	}
	ruxnwddm_record_ulong64(L"ScanoutAddress", (ULONG64)s->phys.QuadPart);
	ruxnwddm_record_ulong(L"ScanoutWidth", s->width);
	ruxnwddm_record_ulong(L"ScanoutHeight", s->height);
	ruxnwddm_record_ulong(L"ScanoutPitch", s->pitch);
	return STATUS_SUCCESS;
}

void ruxnwddm_scanout_close(RUXNWDDM_ADAPTER *a)
{
	RUXNWDDM_SCANOUT *s = &a->scanout;

	if (s->va)
		MmUnmapIoSpace(s->va, s->bytes);
	s->va = NULL;
}
