/* SPDX-License-Identifier: MIT */
/* Included by the pinned kosm_host_vdec.m. One Mac graphics helper per
 * VM. A Windows kernel opts the entire registry out of user imports before
 * the first decoder OPEN, including for contexts that were already open. */
#include "dxva_import.h"
#include "../../guest/drivers/windows-pvg/ruxnwddm/kosm_dxva.h"

// Include detached contexts. The kernel ring orders probes after submits,
// even if a timed-out request's reply slot has already been reused.
static _Atomic unsigned dxva_writes;

static void
dxva_answer(struct kosm_host *h, _Atomic uint64_t *reply, uint64_t sequence, unsigned status)
{
   /* A late completion cannot satisfy or overwrite a later request. */
   if (atomic_compare_exchange_strong_explicit(reply, &sequence, sequence | status,
                                               memory_order_release, memory_order_relaxed))
      kh_raise_irq(h);
}

static struct kh_region *
dxva_target(struct kh_ctx *c, const struct kosm_dxva_import *req, unsigned i)
{
   const struct kosm_dxva_plane *p = &req->plane[i];
   struct kh_region *r = kh_region_get(c, p->region);
   if (!r || r->serial != p->serial || !r->buffer ||
       (r->kind != KOSM_REGION_GUEST && r->kind != KOSM_REGION_PAGES) ||
       (r->flags & KOSM_REGION_STREAMS) ||
       !kosm_dxva_fits(r->size, p->offset, p->pitch, req->width, req->height, i, req->format))
      return NULL;
   return r;
}

static bool
dxva_submit(struct kh_ctx *c, const struct kosm_dxva_import *req, _Atomic uint64_t *reply)
{
   const uint32_t fourcc = req->format == KOSM_DXVA_P010 ? KOSM_VDEC_FMT_P010 : KOSM_VDEC_FMT_NV12;
   const int idx = slot_index_of(req->surface);
   if (idx < 0 || !c || c->open_serial != req->open_serial || c->vk ||
       atomic_load(&c->refused) || atomic_load(&c->dxva_pending))
      return false;
   struct kh_region *y = dxva_target(c, req, 0), *uv = dxva_target(c, req, 1);
   if (!y || !uv)
      return false;

   /* Hold the source independently of a session close or decoder death.
    * The use count keeps the pixel buffer pool from recycling the image. */
   pthread_mutex_lock(&g_vdec_lock);
   const struct kh_vdec_entry *e = &g_vdec_slots[idx];
   if (!g_dxva_private || !e->live || !e->tex_y || !e->tex_uv || !e->iosurface ||
       e->fourcc != fourcc || e->surface_id != req->surface ||
       e->pts != req->stamp || e->iosurface_id != req->iosurface_id ||
       e->width != req->width || e->height != req->height) {
      pthread_mutex_unlock(&g_vdec_lock);
      return false;
   }
   if (!g_vdec_queue) {
      id<MTLDevice> device = ensure_device_locked(c->host);
      g_vdec_queue = VDEC_BRIDGE_RETAIN([device newCommandQueue]);
   }
   id<MTLCommandQueue> queue = (__bridge id<MTLCommandQueue>)g_vdec_queue;
   IOSurfaceRef surf = (IOSurfaceRef)CFRetain(e->iosurface);
   IOSurfaceIncrementUseCount(surf);
   void *src[2] = { VDEC_RETAIN_PTR(e->tex_y), VDEC_RETAIN_PTR(e->tex_uv) };
   pthread_mutex_unlock(&g_vdec_lock);

   id<MTLCommandBuffer> cb = [queue commandBuffer];
   id<MTLBlitCommandEncoder> blit = [cb blitCommandEncoder];
   if (blit) {
      for (unsigned i = 0; i < 2; i++) {
         const struct kosm_dxva_plane *p = &req->plane[i];
         MTLSize size = MTLSizeMake((req->width + i) >> i, (req->height + i) >> i, 1);
         id<MTLBuffer> dst = (__bridge id<MTLBuffer>)(i ? uv : y)->buffer;
         [blit copyFromTexture:(__bridge id<MTLTexture>)src[i] sourceSlice:0 sourceLevel:0
                  sourceOrigin:MTLOriginMake(0, 0, 0) sourceSize:size
                      toBuffer:dst destinationOffset:p->offset
          destinationBytesPerRow:p->pitch destinationBytesPerImage:(NSUInteger)p->pitch * size.height];
      }
      [blit endEncoding];
   }
   VDEC_OBJ_RELEASE(src[0]);
   VDEC_OBJ_RELEASE(src[1]);
   if (!blit) {
      IOSurfaceDecrementUseCount(surf);
      CFRelease(surf);
      return false;
   }

   /* The ring thread owns the table until submission. Its region reaper
    * waits for refs, and the context closer counts dxva_pending as work. */
   atomic_fetch_add(&y->refs, 1);
   atomic_fetch_add(&uv->refs, 1);
   atomic_fetch_add(&c->dxva_pending, 1);
   atomic_fetch_add(&dxva_writes, 1);
   uint64_t sequence = req->sequence;
   [cb addCompletedHandler:^(id<MTLCommandBuffer> done) {
      IOSurfaceDecrementUseCount(surf);
      CFRelease(surf);
      pthread_mutex_lock(&c->compl_lock);
      atomic_fetch_sub(&y->refs, 1);
      atomic_fetch_sub(&uv->refs, 1);
      atomic_fetch_add(&c->reap_seq, 1);
      atomic_fetch_sub(&dxva_writes, 1);
      if (!atomic_load(&c->gone))
         dxva_answer(c->host, reply, sequence, done.status == MTLCommandBufferStatusCompleted ?
                     KOSM_DXVA_DONE : KOSM_DXVA_FAILED);
      pthread_mutex_unlock(&c->compl_lock);
      atomic_fetch_sub_explicit(&c->dxva_pending, 1, memory_order_release);
   }];
   [cb commit];
   return true;
}

void
kh_dxva_import(struct kosm_host *h, uint32_t index, const uint32_t *record, uint32_t words)
{
   struct kosm_dxva_import req;
   if (words != KOSM_WORDS(req) || index >= KOSM_MAX_CONTEXTS ||
       h->kring - (uint8_t *)h->kb < KOSM_KERNEL_BLOCK_MOST + sizeof(uint64_t))
      return;
   memcpy(&req, record, sizeof(req));
   if (req.version != KOSM_DXVA_VERSION || !req.sequence || (req.sequence & 3))
      return;
   _Atomic uint64_t *reply = (_Atomic uint64_t *)((uint8_t *)h->kb + KOSM_KERNEL_BLOCK_MOST);
   if (atomic_load_explicit(reply, memory_order_acquire) != req.sequence)
      return;
   if (req.format != KOSM_DXVA_NV12 && req.format != KOSM_DXVA_P010) {
      dxva_answer(h, reply, req.sequence, KOSM_DXVA_REFUSED);
      return;
   }
   if (!req.surface) {
      pthread_mutex_lock(&g_vdec_lock);
      g_dxva_private = true;
      pthread_mutex_unlock(&g_vdec_lock);
      dxva_answer(h, reply, req.sequence, atomic_load(&dxva_writes) ?
                  KOSM_DXVA_REFUSED : KOSM_DXVA_DONE);
      return;
   }
   @autoreleasepool {
      if (!dxva_submit(h->ctx[index], &req, reply))
         dxva_answer(h, reply, req.sequence, KOSM_DXVA_REFUSED);
   }
}
