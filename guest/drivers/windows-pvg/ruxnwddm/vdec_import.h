// SPDX-License-Identifier: GPL-2.0-only OR MIT
// Called by the serialized video port. The kernel block is never mapped
// to the process. Do not trust a completion in the user's context block.
#include "kosm_dxva.h"

C_ASSERT(KOSM_KRING_OFFSET >= KOSM_KERNEL_BLOCK_MOST + sizeof(ULONG64));
C_ASSERT(sizeof(struct kosm_dxva_import) == 80);
C_ASSERT((KOSM_SURFACE_OWN | KOSM_VDEC_SURFACE_BASE) == VIDEO_SURFACE_BASE);
C_ASSERT(KOSM_VDEC_SURFACE_SLOTS == VIDEO_SURFACE_SLOTS);

static volatile LONG64 *video_reply(RUXNWDDM_KOSM *k)
{
	return (volatile LONG64 *)((volatile UCHAR *)k->kb + KOSM_KERNEL_BLOCK_MOST);
}

static int video_submit(struct video_port *p, struct kosm_dxva_import *req, ULONG index)
{
	RUXNWDDM_KOSM *k = p->kosm;
	if (k->stopping || kosm_helper_gone(k)) return 0;
	req->hdr = KOSM_HDR(KOSM_OP_VDEC_IMPORT, KOSM_WORDS(*req), index);
	req->version = KOSM_DXVA_VERSION;
	p->sequence += 4;
	if (!p->sequence) p->sequence = 4;
	req->sequence = p->sequence;
	InterlockedExchange64(video_reply(k), (LONG64)req->sequence);
	return NT_SUCCESS(kosm_kring_try_put(k, req, sizeof(*req)));
}

static enum video_copy video_wait(struct video_port *p, ULONG ms)
{
	RUXNWDDM_KOSM *k = p->kosm;
	ULONGLONG qpc, last = KeQueryInterruptTimePrecise(&qpc);
	ULONGLONG end = min(last + ms * VIDEO_MS, p->deadline);
	BOOLEAN grace = TRUE;
	LARGE_INTEGER nap;
	for (;;) {
		ULONG64 result = (ULONG64)*video_reply(k);
		KeMemoryBarrier();
		if (result == (p->sequence | KOSM_DXVA_DONE)) return VIDEO_COPIED;
		if (result == (p->sequence | KOSM_DXVA_REFUSED)) return VIDEO_NO_COPY;
		ULONGLONG now = KeQueryInterruptTimePrecise(&qpc);
		// After a long gap between wakes (e.g. VM resume), give the
		// helper one more chance within the original request deadline.
		if (grace && now - last >= 250 * VIDEO_MS) {
			end = min(max(end, now + 250 * VIDEO_MS), p->deadline);
			grace = FALSE;
		}
		last = now;
		if (result != p->sequence || k->stopping || kosm_helper_gone(k) || now >= end) {
			ruxnwddm_klog_event("video import (sequence, reply, late us)", p->sequence, result,
					    now >= end ? (now - end) / 10 : 0, k->stopping | kosm_helper_gone(k) << 1);
			return VIDEO_FAILED;
		}
		// A relative sleep can last a full system tick. Vector 2
		// wakes us on completion. Only the matching reply counts.
		nap.QuadPart = -(LONGLONG)min(end - now, 16 * VIDEO_MS);
		KeWaitForSingleObject(&k->adapter->video_wake, Executive, KernelMode, FALSE, &nap);
	}
}

static int video_import_available(RUXNWDDM_KOSM *k)
{
	return k && k->kb && k->dev && !k->stopping && !kosm_helper_gone(k) &&
	       (k->dev->caps.features & KOSM_FEATURE_VDEC_IOSURFACE);
}

static enum video_copy video_import_probe(struct video_port *p)
{
	struct kosm_dxva_import probe = {0};
	if (!video_import_available(p->kosm) || !video_submit(p, &probe, 0)) return VIDEO_NO_COPY;
	return video_wait(p, 250);
}

static NTSTATUS video_idle_check(struct video_port *p)
{
	if (KeQueryInterruptTime() < p->retry_idle) return STATUS_DEVICE_BUSY;
	enum video_copy result = video_import_probe(p);
	if (result == VIDEO_FAILED) p->retry_idle = KeQueryInterruptTime() + 5000 * VIDEO_MS;
	else p->retry_idle = 0;
	return result == VIDEO_COPIED ? STATUS_SUCCESS : STATUS_DEVICE_BUSY;
}

static int video_protected_import(void *io)
{
	struct video_port *p = io;
	if (p->protection) return video_import_available(p->kosm);
	if (KeQueryInterruptTime() < p->retry_probe) return 0;
	enum video_copy result = video_import_probe(p);
	// An older host can advertise IOSurfaces but ignore the probe.
	// A missed reply must not disable imports for the life of the adapter.
	if (result == VIDEO_FAILED) p->retry_probe = KeQueryInterruptTime() + 5000 * VIDEO_MS;
	p->protection = result == VIDEO_COPIED;
	return p->protection;
}

// A staging Map can point at a suballocation. Resolve it in the kernel's
// table and send the serial as well as the index. Never dereference it.
static int video_region(RUXNWDDM_KOSM_CTX *ctx, const struct video_target *target,
			struct kosm_dxva_import *req, unsigned i)
{
	for (ULONG j = 1; j < KOSM_REGIONS; ++j) {
		RUXNWDDM_KOSM_REGION *r = ctx->regions[j];
		if (!r || !r->user_va || (r->flags & KOSM_REGION_STREAMS) ||
		    (r->kind != KOSM_REGION_GUEST && r->kind != KOSM_REGION_PAGES)) continue;
		uint64_t va = (ULONG_PTR)r->user_va, at = target->address[i];
		if (at < va || at - va >= r->size || at - va > UINT32_MAX) continue;
		uint32_t off = (uint32_t)(at - va);
		if (!kosm_dxva_fits(r->size, off, target->pitch[i], req->width, req->height, i, req->format))
			return 0;
		req->plane[i] = (struct kosm_dxva_plane){ j, r->serial, off, target->pitch[i] };
		return 1;
	}
	return 0;
}

static enum video_copy video_import(void *io, const struct video_target *target,
				    const struct vdec_surface_meta *meta)
{
	struct video_port *p = io;
	RUXNWDDM_KOSM *k = p->kosm;
	if (!k || p->protection <= 0 || !target->address[1] ||
	    (meta->fourcc != VDEC_FOURCC_NV12 && meta->fourcc != VDEC_FOURCC_P010))
		return VIDEO_NO_COPY;
	struct kosm_dxva_import req = {
		.stamp = meta->pts, .surface = meta->surface_handle, .iosurface_id = meta->iosurface_id,
		.width = meta->width, .height = meta->height,
		.format = meta->fourcc == VDEC_FOURCC_P010 ? KOSM_DXVA_P010 : KOSM_DXVA_NV12
	};
	for (ULONG i = 0; i < KOSM_MAX_CONTEXTS; ++i) {
		KIRQL irql;
		KeAcquireSpinLock(&k->ctx_lock, &irql);
		RUXNWDDM_KOSM_CTX *ctx = k->ctx[i];
		if (ctx && ctx->process == PsGetCurrentProcess()) kosm_ctx_hold(ctx);
		else ctx = NULL;
		KeReleaseSpinLock(&k->ctx_lock, irql);
		if (!ctx) continue;
		// Put the import ahead of a racing REGION_FREE or CTX_CLOSE.
		ruxnwddm_lock(&ctx->lock);
		req.open_serial = ctx->open_serial;
		int submitted = !ctx->closed && video_region(ctx, target, &req, 0) &&
				video_region(ctx, target, &req, 1) && video_submit(p, &req, i);
		ruxnwddm_unlock(&ctx->lock);
		kosm_ctx_drop(ctx);
		if (submitted) return video_wait(p, 2000);
	}
	return VIDEO_NO_COPY;
}
