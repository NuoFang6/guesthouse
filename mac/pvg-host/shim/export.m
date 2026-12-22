// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//
// The guest's frames for other processes, as plain C functions for src/export.rs.
//
// A few IOSurfaces, called slots, each with a Metal texture over it, are handed to readers
// through rmframes (rmframes/, the same files QEMU's frame-export uses). The display draws a
// frame into a slot's texture on the GPU, and each reader gets the slot's IOSurface by its Mach
// port. Nothing here reads or writes a pixel, and nothing locks a surface.
//
// pvg_export_open may be called from any thread. Every other function is called from the one
// thread src/export.rs keeps, so the slots change only between frames. What readers send, and
// the notice that one died, are taken on rmframes' own queue.

#import <CoreGraphics/CGColorSpace.h>
#import <Foundation/Foundation.h>
#import <IOSurface/IOSurface.h>
#import <Metal/Metal.h>
#include <mach/mach_time.h>
#include <stdatomic.h>
#import <objc/runtime.h>

#include "rmframes/rmframes.h"
#include "rmframes/rmframes_pub.h"

@protocol GuesthouseFrameSyncBroker
- (void)registerEvent:(MTLSharedEventHandle *)handle
           forService:(NSString *)service
                reply:(void (^)(BOOL))reply;
- (void)unregisterEventForService:(NSString *)service;
@end

enum {
   // All a SLOTS message carries, as QEMU's frame-export has: rmhost holds up to four (one kept
   // for a viewer, two in its encoder, one waiting), the app up to three, and one is drawn.
   SLOTS = RMF_MAX_SLOTS,
   // Up to half the rmframes slots can map helper-owned zero-copy scanout IOSurfaces directly,
   // reserving the remaining slots for fallback GPU blits.
   MAX_DIRECT_SLOTS = 4,
   BYTES_PER_PIXEL = 4,
   DIRECT_INCOMPATIBLE = -1,
   DIRECT_NEEDS_REGISTER = -2,
};

@interface PVGExport : NSObject {
 @public
   rmf_pub *publisher;
   // Live slot table passed to rmframes (non-owning views of direct_surfaces + blit_surfaces).
   IOSurfaceRef surfaces[SLOTS];
   id<MTLTexture> textures[SLOTS];
   uint32_t count;
   // Owned fallback blit surfaces allocated at resize.
   IOSurfaceRef blit_surfaces[SLOTS];
   id<MTLTexture> blit_textures[SLOTS];
   uint32_t blit_count;
   // Owned references to helper-owned zero-copy IOSurfaces mapped into slots [0, direct_count).
   IOSurfaceRef direct_surfaces[MAX_DIRECT_SLOTS];
   uint32_t direct_ids[MAX_DIRECT_SLOTS];
   uint32_t direct_mappings[MAX_DIRECT_SLOTS];
   bool direct_forgotten[MAX_DIRECT_SLOTS];
   uint32_t direct_count;
   uint32_t direct_evict_cursor;
   uint32_t cur_width;
   uint32_t cur_height;
   uint32_t cur_rmf_format;
   uint32_t cur_bpp;
   CFStringRef cur_color_space;
   NSString *service_name;
   id<MTLSharedEvent> shared_event;
   NSXPCConnection *broker_conn;
   atomic_bool gpu_sync_ready;
   atomic_uint_fast64_t next_signal;
}
@end

@implementation PVGExport
- (void)dealloc
{
   atomic_store(&gpu_sync_ready, false);
   if (broker_conn) {
      if (service_name.length) {
         [[broker_conn remoteObjectProxyWithErrorHandler:^(NSError *err) {
            (void)err;
         }] unregisterEventForService:service_name];
      }
      [broker_conn invalidate];
      broker_conn = nil;
   }
   for (uint32_t i = 0; i < direct_count; ++i)
      if (direct_surfaces[i])
         CFRelease(direct_surfaces[i]);
   for (uint32_t i = 0; i < blit_count; ++i)
      if (blit_surfaces[i])
         CFRelease(blit_surfaces[i]);
   if (publisher)
      rmf_pub_close(publisher);
}
@end

// How long after the agent went away to register the event with the one launchd starts next.
static const int64_t REREGISTER_DELAY_NS = NSEC_PER_SEC;

static void register_event(PVGExport *export);

static void
register_event_later(PVGExport *export)
{
   atomic_store(&export->gpu_sync_ready, false);
   __weak PVGExport *weakExport = export;
   dispatch_after(dispatch_time(DISPATCH_TIME_NOW, REREGISTER_DELAY_NS),
                  dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
                     PVGExport *strong = weakExport;
                     if (strong)
                        register_event(strong);
                  });
}

// Hands the frame event to the agent, which gives it to the windows. The agent forgets it when it
// quits, and launchd starts it again on the next message, so this runs again each time the
// connection is lost. The event stays the same, so a window that has it keeps it.
static void
register_event(PVGExport *export)
{
#ifdef GH_DEVELOPMENT
   const char *disabled = getenv("GUESTHOUSE_NO_FRAME_SYNC_BROKER");
   if (disabled && strcmp(disabled, "1") == 0)
      return;
#endif
   MTLSharedEventHandle *handle = [export->shared_event newSharedEventHandle];
   if (!handle)
      return;
   NSXPCConnection *conn;
   @synchronized(export) {
      if (!export->broker_conn) {
         NSXPCConnection *fresh =
            [[NSXPCConnection alloc] initWithMachServiceName:@"com.ruxn.guesthouse.framesync" options:0];
         NSXPCInterface *iface = [NSXPCInterface interfaceWithProtocol:@protocol(GuesthouseFrameSyncBroker)];
         [iface setClasses:[NSSet setWithObject:[MTLSharedEventHandle class]]
               forSelector:@selector(registerEvent:forService:reply:)
             argumentIndex:0
                   ofReply:NO];
         fresh.remoteObjectInterface = iface;
         __weak PVGExport *weakExport = export;
         fresh.interruptionHandler = ^{
            PVGExport *strong = weakExport;
            if (strong)
               register_event_later(strong);
         };
         fresh.invalidationHandler = ^{
            PVGExport *strong = weakExport;
            if (!strong)
               return;
            @synchronized(strong) {
               strong->broker_conn = nil;
            }
            register_event_later(strong);
         };
         [fresh resume];
         export->broker_conn = fresh;
      }
      conn = export->broker_conn;
   }
   __weak PVGExport *weakExport = export;
   id<GuesthouseFrameSyncBroker> proxy = [conn remoteObjectProxyWithErrorHandler:^(NSError *err) {
      (void)err;
      PVGExport *strong = weakExport;
      if (strong)
         atomic_store(&strong->gpu_sync_ready, false);
   }];
   [proxy registerEvent:handle
             forService:export->service_name
                  reply:^(BOOL ok) {
                     PVGExport *strong = weakExport;
                     if (strong)
                        atomic_store(&strong->gpu_sync_ready, ok ? true : false);
                  }];
}

// Checks in `name` with the bootstrap server, for readers to look up. NULL if the name is taken
// or refused, with the reason in `error`.
void *
pvg_export_open(const char *name, char *error, size_t room)
{
   @autoreleasepool {
      rmf_pub *publisher = rmf_pub_open(name, error, room);
      if (!publisher)
         return NULL;
      PVGExport *export = [PVGExport new];
      export->publisher = publisher;
      export->service_name = @(name);
      atomic_init(&export->gpu_sync_ready, false);
      atomic_init(&export->next_signal, 1);
      return (__bridge_retained void *)export;
   }
}

static void
surface_spec_for_format(uint32_t format, uint32_t *rmf_format, MTLPixelFormat *mtl_format,
                        uint32_t *bpp, CFStringRef *color_space)
{
   switch (format) {
   case RMF_FORMAT_RGBA16F:
      *rmf_format = RMF_FORMAT_RGBA16F;
      *mtl_format = MTLPixelFormatRGBA16Float;
      *bpp = 8;
      *color_space = kCGColorSpaceExtendedLinearSRGB;
      break;
   case RMF_FORMAT_BGR10A2:
      *rmf_format = RMF_FORMAT_BGR10A2;
      *mtl_format = MTLPixelFormatBGR10A2Unorm;
      *bpp = 4;
      *color_space = kCGColorSpaceITUR_2100_PQ;
      break;
   default:
      *rmf_format = RMF_FORMAT_BGRA;
      *mtl_format = MTLPixelFormatBGRA8Unorm;
      *bpp = BYTES_PER_PIXEL;
      *color_space = kCGColorSpaceSRGB;
      break;
   }
}

static IOSurfaceRef
new_surface(uint32_t width, uint32_t height, uint32_t rmf_format, uint32_t bpp, CFStringRef color_space)
{
   size_t row = IOSurfaceAlignProperty(kIOSurfaceBytesPerRow, (size_t)width * bpp);
   NSDictionary *properties = @{
      (id)kIOSurfaceWidth : @(width),
      (id)kIOSurfaceHeight : @(height),
      (id)kIOSurfaceBytesPerElement : @(bpp),
      (id)kIOSurfaceBytesPerRow : @(row),
      (id)kIOSurfaceAllocSize : @(IOSurfaceAlignProperty(kIOSurfaceAllocSize, row * height)),
      (id)kIOSurfacePixelFormat : @(rmf_format),
   };
   IOSurfaceRef surface = IOSurfaceCreate((__bridge CFDictionaryRef)properties);
   if (surface && color_space)
      IOSurfaceSetValue(surface, kIOSurfaceColorSpace, color_space);
   return surface;
}

static void
rebuild_slot_table(PVGExport *export)
{
   uint32_t total = 0;
   for (uint32_t i = 0; i < export->direct_count && total < SLOTS; ++i) {
      export->surfaces[total] = export->direct_surfaces[i];
      export->textures[total] = nil;
      total++;
   }
   for (uint32_t i = 0; i < export->blit_count && total < SLOTS; ++i) {
      export->surfaces[total] = export->blit_surfaces[i];
      export->textures[total] = export->blit_textures[i];
      total++;
   }
   for (uint32_t i = total; i < SLOTS; ++i) {
      export->surfaces[i] = NULL;
      export->textures[i] = nil;
   }
   export->count = total;
}

// New slots for a picture of this size and format, on the display's Metal device and with the
// usage its frames need, announced to the reader with a new generation. Slots of the old size or
// format are not handed out again; a reader that still holds one keeps its own reference to the
// surface. Returns how many slots were made: none for a size of zero, or if the GPU had no room.
uint32_t
pvg_export_resize(void *opaque, void *opaque_metal, uint64_t usage, uint32_t width, uint32_t height,
                  uint32_t format)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   id<MTLDevice> metal = (__bridge id<MTLDevice>)opaque_metal;
   uint32_t rmf_format = RMF_FORMAT_BGRA;
   MTLPixelFormat mtl_format = MTLPixelFormatBGRA8Unorm;
   uint32_t bpp = BYTES_PER_PIXEL;
   CFStringRef color_space = kCGColorSpaceSRGB;
   surface_spec_for_format(format, &rmf_format, &mtl_format, &bpp, &color_space);
   @autoreleasepool {
      for (uint32_t i = 0; i < export->direct_count; ++i) {
         if (export->direct_surfaces[i]) {
            CFRelease(export->direct_surfaces[i]);
            export->direct_surfaces[i] = NULL;
         }
         export->direct_ids[i] = 0;
         export->direct_mappings[i] = 0;
         export->direct_forgotten[i] = false;
      }
      export->direct_count = 0;
      export->direct_evict_cursor = 0;
      for (uint32_t i = 0; i < export->blit_count; ++i) {
         export->blit_textures[i] = nil;
         if (export->blit_surfaces[i]) {
            CFRelease(export->blit_surfaces[i]);
            export->blit_surfaces[i] = NULL;
         }
      }
      export->blit_count = 0;
      export->count = 0;
      export->cur_width = width;
      export->cur_height = height;
      export->cur_rmf_format = rmf_format;
      export->cur_bpp = bpp;
      export->cur_color_space = color_space;
      if (width && height) {
         MTLTextureDescriptor *descriptor =
            [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:mtl_format
                                                               width:width
                                                              height:height
                                                           mipmapped:NO];
         descriptor.usage = (MTLTextureUsage)usage;
         descriptor.storageMode = MTLStorageModeShared;
         for (uint32_t i = 0; i < SLOTS; ++i) {
            IOSurfaceRef surface = new_surface(width, height, rmf_format, bpp, color_space);
            id<MTLTexture> texture =
               surface ? [metal newTextureWithDescriptor:descriptor iosurface:surface plane:0] : nil;
            if (!texture) {
               if (surface)
                  CFRelease(surface);
               break;
            }
            export->blit_surfaces[i] = surface;
            export->blit_textures[i] = texture;
            export->blit_count++;
         }
      }
      rebuild_slot_table(export);
      rmf_pub_set_slots_format(export->publisher, export->surfaces, export->count, width, height,
                               rmf_format);
      if (!export->shared_event && metal && export->service_name.length) {
         id<MTLSharedEvent> event = [metal newSharedEvent];
         if (event) {
            export->shared_event = event;
            register_event(export);
         }
      }
      return export->count;
   }
}

// Checks whether `opaque_surface` is compatible with the current export geometry/format and
// whether it is already mapped into a direct zero-copy slot.
// Returns >= 0 (slot index) if ready, DIRECT_NEEDS_REGISTER (-2) if compatible but not yet mapped,
// or DIRECT_INCOMPATIBLE (-1) if it must use the GPU-blit fallback.
int32_t
pvg_export_check_direct(void *opaque, void *opaque_surface, uint32_t width, uint32_t height,
                        uint32_t format)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   IOSurfaceRef surface = (IOSurfaceRef)opaque_surface;
   if (!export || !surface || export->count == 0 || export->blit_count < 2)
      return DIRECT_INCOMPATIBLE;
   uint32_t rmf_format = RMF_FORMAT_BGRA;
   MTLPixelFormat mtl_format = MTLPixelFormatBGRA8Unorm;
   uint32_t bpp = BYTES_PER_PIXEL;
   CFStringRef color_space = kCGColorSpaceSRGB;
   surface_spec_for_format(format, &rmf_format, &mtl_format, &bpp, &color_space);
   if (width != export->cur_width || height != export->cur_height ||
       rmf_format != export->cur_rmf_format || bpp != export->cur_bpp)
      return DIRECT_INCOMPATIBLE;
   if (IOSurfaceGetWidth(surface) != width || IOSurfaceGetHeight(surface) != height ||
       IOSurfaceGetBytesPerElement(surface) != bpp ||
       IOSurfaceGetPixelFormat(surface) != rmf_format || IOSurfaceGetPlaneCount(surface) > 1)
      return DIRECT_INCOMPATIBLE;
   uint32_t sid = IOSurfaceGetID(surface);
   if (!sid)
      return DIRECT_INCOMPATIBLE;
   for (uint32_t i = 0; i < export->direct_count; ++i) {
      if (export->direct_ids[i] == sid)
         return (int32_t)i;
   }
   return DIRECT_NEEDS_REGISTER;
}

// Maps a compatible helper-owned IOSurface into a direct zero-copy slot and announces the updated
// slot table as a new rmframes generation. Caller must drain all in-flight exports first.
int32_t
pvg_export_register_direct(void *opaque, void *opaque_surface, uint32_t mapping_id)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   IOSurfaceRef surface = (IOSurfaceRef)opaque_surface;
   if (!export || !surface || export->count == 0)
      return DIRECT_INCOMPATIBLE;
   uint32_t sid = IOSurfaceGetID(surface);
   if (!sid)
      return DIRECT_INCOMPATIBLE;
   for (uint32_t i = 0; i < export->direct_count; ++i) {
      if (export->direct_ids[i] == sid) {
         export->direct_mappings[i] = mapping_id;
         export->direct_forgotten[i] = false;
         return (int32_t)i;
      }
   }
   if (export->cur_color_space)
      IOSurfaceSetValue(surface, kIOSurfaceColorSpace, export->cur_color_space);
   uint32_t idx = 0;
   if (export->direct_count < MAX_DIRECT_SLOTS) {
      idx = export->direct_count++;
   } else {
      bool found = false;
      for (uint32_t i = 0; i < export->direct_count; ++i) {
         if (export->direct_forgotten[i]) {
            idx = i;
            found = true;
            break;
         }
      }
      if (!found)
         idx = export->direct_evict_cursor++ % MAX_DIRECT_SLOTS;
      if (export->direct_surfaces[idx])
         CFRelease(export->direct_surfaces[idx]);
   }
   export->direct_surfaces[idx] = (IOSurfaceRef)CFRetain(surface);
   export->direct_ids[idx] = sid;
   export->direct_mappings[idx] = mapping_id;
   export->direct_forgotten[idx] = false;
   rebuild_slot_table(export);
   rmf_pub_set_slots_format(export->publisher, export->surfaces, export->count,
                            export->cur_width, export->cur_height, export->cur_rmf_format);
   return (int32_t)idx;
}

void
pvg_export_forget_direct(void *opaque, uint32_t mapping_id)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   if (!export)
      return;
   for (uint32_t i = 0; i < export->direct_count; ++i) {
      if (export->direct_mappings[i] == mapping_id)
         export->direct_forgotten[i] = true;
   }
}

// Acquires a registered direct zero-copy slot if uncontended by rmframes readers and in-flight
// exports. Note: do NOT reject on IOSurfaceIsInUse() here because the producer's own in-flight
// Metal render pass (synchronized via wait_event/wait_value) increments the kernel IOSurface use
// count while executing; rmframes readers already hold their slot bit until WindowServer/Metal
// release completes.
bool
pvg_export_acquire_direct(void *opaque, int32_t slot, uint32_t *generation)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   if (!export || slot < 0 || (uint32_t)slot >= export->direct_count)
      return false;
   if (!export->surfaces[slot])
      return false;
   return rmf_pub_acquire_slot(export->publisher, slot, generation) == slot;
}

// A fallback blit slot no reader holds, now the caller's to draw into: its texture, its number and
// its generation. Restricted to [direct_count, count) so fallback blits never overwrite direct
// helper-owned scanout surfaces. NULL when readers hold every blit slot.
void *
pvg_export_acquire(void *opaque, int32_t *slot, uint32_t *generation)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   int taken = rmf_pub_acquire_range(export->publisher, export->direct_count, export->count,
                                     generation);
   if (taken < 0)
      return NULL;
   if ((uint32_t)taken >= export->count || !export->textures[taken]) {
      rmf_pub_cancel(export->publisher, *generation, taken);
      return NULL;
   }
   *slot = taken;
   return (__bridge void *)export->textures[taken];
}

// The slot's frame is drawn: every reader is told, without waiting for any.
void
pvg_export_publish(void *opaque, int32_t slot, uint32_t generation)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   rmf_pub_publish(export->publisher, generation, slot, mach_absolute_time());
}

uint64_t
pvg_mach_time_now(void)
{
   return mach_absolute_time();
}

void *
pvg_export_shared_event(void *opaque, uint64_t *signal_value)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   if (!atomic_load(&export->gpu_sync_ready) || !export->shared_event) {
      *signal_value = 0;
      return NULL;
   }
   *signal_value = atomic_fetch_add(&export->next_signal, 1);
   return (__bridge void *)export->shared_event;
}

uint64_t
pvg_export_publish_gpu(void *opaque, int32_t slot, uint32_t generation, uint64_t host_time,
                       uint64_t signal_value)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   return rmf_pub_publish_gpu(export->publisher, generation, slot, host_time, signal_value);
}

void
pvg_export_complete_gpu(void *opaque, int32_t slot, uint32_t generation, uint64_t host_time,
                        uint64_t sequence, bool completed)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   rmf_pub_complete_gpu(export->publisher, generation, slot, host_time, sequence, completed);
}

// Nothing was drawn into the slot after all.
void
pvg_export_cancel(void *opaque, int32_t slot, uint32_t generation)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   rmf_pub_cancel(export->publisher, generation, slot);
}

void
pvg_export_cursor_glyph(void *opaque, const uint8_t *pixels, uint32_t width, uint32_t height,
                        uint32_t hot_x, uint32_t hot_y)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   rmf_pub_set_cursor_glyph(export->publisher, pixels, width, height, hot_x, hot_y);
}

void
pvg_export_cursor_state(void *opaque, int32_t x, int32_t y, bool shown)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   rmf_pub_set_cursor_state(export->publisher, x, y, shown);
}

// Frame messages readers were sent (a frame to two readers is two), and those that could not be
// sent (a reader's queue was full or it had gone), as rmframes counts them.
void
pvg_export_counts(void *opaque, uint64_t *sent, uint64_t *dropped)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   rmf_pub_counts(export->publisher, sent, dropped);
}

// How many readers there are now.
uint32_t
pvg_export_readers(void *opaque)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   return rmf_pub_readers(export->publisher);
}

void
pvg_export_defer(void *opaque)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   rmf_pub_defer(export->publisher);
}

// Copies a slot's picture out, for the control socket's `frame` while Kosmodrom's display shows:
// the slot's own pixels (four bytes, blue first, or eight for an RGhA slot: four halves, red
// first), rows from the top with no gap; *bytes_per_pixel says which. Returns false, with nothing
// written, if there is no such slot or `room` is too small. The slot may be drawn into meanwhile;
// the copy is then of two frames, as any reader's could be.
bool
pvg_export_copy_slot(void *opaque, int32_t slot, uint8_t *pixels, size_t room, uint32_t *width,
                     uint32_t *height, uint32_t *bytes_per_pixel)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   if (slot < 0 || (uint32_t)slot >= export->count)
      return false;
   IOSurfaceRef surface = export->surfaces[slot];
   size_t wide = IOSurfaceGetWidth(surface), high = IOSurfaceGetHeight(surface);
   size_t bpe = IOSurfaceGetBytesPerElement(surface);
   if ((bpe != BYTES_PER_PIXEL && bpe != 8) || !wide || !high || wide * high * bpe > room)
      return false;
   if (IOSurfaceLock(surface, kIOSurfaceLockReadOnly, NULL) != kIOReturnSuccess)
      return false;
   const uint8_t *base = IOSurfaceGetBaseAddress(surface);
   size_t row = IOSurfaceGetBytesPerRow(surface);
   for (size_t y = 0; y < high; ++y)
      memcpy(pixels + y * wide * bpe, base + y * row, wide * bpe);
   IOSurfaceUnlock(surface, kIOSurfaceLockReadOnly, NULL);
   *width = (uint32_t)wide;
   *height = (uint32_t)high;
   *bytes_per_pixel = (uint32_t)bpe;
   return true;
}

// Gives the name up and lets the slots go. Readers are told the publisher has gone.
void
pvg_export_close(void *opaque)
{
   @autoreleasepool {
      PVGExport *export = (__bridge_transfer PVGExport *)opaque;
      (void)export;
   }
}

// ---------------------------------------------------------------------------------------------
// Surfaces Kosmodrom's library keeps itself (Mesa's bridge/remote/PROTOCOL.md section 7, protocol
// 1.9): the library hands out a texture over the guest's pages, and what is here copies it into a
// slot's texture, on a queue of its own on the system's default Metal device, which is the
// library's device and the one the slots are made on.

enum {
   OWN_COMMITTED = 0,
   // The textures must share a size, device and supported scanout format.
   OWN_MISMATCH = 2,
   OWN_FAILED = 3,
};

// A command queue for such copies, retained for the caller, or NULL.
void *
pvg_own_queue_new(void)
{
   @autoreleasepool {
      id<MTLDevice> metal = MTLCreateSystemDefaultDevice();
      id<MTLCommandQueue> queue = [metal newCommandQueue];
      queue.label = @"guesthouse.frame-export.kosm";
      return queue ? (void *)CFBridgingRetain(queue) : NULL;
   }
}

// The queue's device, which lives as long as the queue.
void *
pvg_own_queue_device(void *queue)
{
   return (__bridge void *)((__bridge id<MTLCommandQueue>)queue).device;
}

// Lets go of a queue of pvg_own_queue_new or of a texture the library handed out.
void
pvg_own_release(void *object)
{
   if (object)
      CFRelease(object);
}

// Read normalized channel values and let the destination pack them in its own order.
static bool
draw_packed(id<MTLCommandQueue> queue, id<MTLCommandBuffer> commands,
            id<MTLTexture> from, id<MTLTexture> to)
{
   static char bgra_key, bgr10_key;
   const void *key = to.pixelFormat == MTLPixelFormatBGRA8Unorm ? &bgra_key : &bgr10_key;
   id<MTLRenderPipelineState> pipeline = objc_getAssociatedObject(queue, key);
   if (!pipeline) {
      NSString *src = @"#include <metal_stdlib>\nusing namespace metal;\n"
         "vertex float4 v(uint i [[vertex_id]]) { const float2 p[] = {float2(-1,-1), "
         "float2(3,-1), float2(-1,3)}; return float4(p[i],0,1); }"
         "fragment float4 f(float4 p [[position]], texture2d<float, access::read> tex [[texture(0)]]) "
         "{ return tex.read(uint2(p.xy)); }";
      NSError *error = nil;
      id<MTLLibrary> lib = [queue.device newLibraryWithSource:src options:nil error:&error];
      if (!lib) { NSLog(@"Kosm packed shader: %@", error); return false; }
      MTLRenderPipelineDescriptor *desc = [MTLRenderPipelineDescriptor new];
      desc.vertexFunction = [lib newFunctionWithName:@"v"];
      desc.fragmentFunction = [lib newFunctionWithName:@"f"];
      desc.colorAttachments[0].pixelFormat = to.pixelFormat;
      pipeline = [queue.device newRenderPipelineStateWithDescriptor:desc error:&error];
      if (!pipeline) { NSLog(@"Kosm packed pipeline: %@", error); return false; }
      objc_setAssociatedObject(queue, key, pipeline, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
   }
   MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
   pass.colorAttachments[0].texture = to;
   pass.colorAttachments[0].loadAction = MTLLoadActionDontCare;
   pass.colorAttachments[0].storeAction = MTLStoreActionStore;
   id<MTLRenderCommandEncoder> enc = [commands renderCommandEncoderWithDescriptor:pass];
   if (!enc) return false;
   [enc setRenderPipelineState:pipeline];
   [enc setFragmentTexture:from atIndex:0];
   [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
   [enc endEncoding];
   return true;
}

// Copies `from`, a texture over a surface the library keeps, into a slot's texture on `queue`, on
// the GPU, without waiting, as the display's frame is drawn into one. Both textures are checked
// first; nothing is touched otherwise. `wait_event`, `ready` and `event` may be NULL. When
// `wait_event` is non-NULL and `wait_value > 0`, the command buffer waits on the GPU for that
// shared event value before reading `from`. Returns OWN_COMMITTED if the copy was committed;
// otherwise neither `ready` nor `done` is called.
int
pvg_own_show_texture(void *opaque_queue, void *opaque_from, void *opaque_texture,
                     void *opaque_wait_event, uint64_t wait_value, void *opaque_event,
                     uint64_t signal_value, void (*ready)(void *context), void *ready_context,
                     void (*done)(void *context, bool completed, uint64_t gpu_ns), void *done_context)
{
   id<MTLCommandQueue> queue = (__bridge id<MTLCommandQueue>)opaque_queue;
   id<MTLTexture> from = (__bridge id<MTLTexture>)opaque_from;
   id<MTLTexture> texture = (__bridge id<MTLTexture>)opaque_texture;
   id<MTLSharedEvent> wait_event = (__bridge id<MTLSharedEvent>)opaque_wait_event;
   id<MTLSharedEvent> event = (__bridge id<MTLSharedEvent>)opaque_event;
   @autoreleasepool {
      @try {
         bool packed = from.pixelFormat == MTLPixelFormatRGB10A2Unorm ||
                       from.pixelFormat == MTLPixelFormatBGR10A2Unorm;
         bool compatible = packed ? (texture.pixelFormat == MTLPixelFormatBGRA8Unorm ||
                                     texture.pixelFormat == MTLPixelFormatBGR10A2Unorm) :
                                    (from.pixelFormat == texture.pixelFormat &&
                                     (from.pixelFormat == MTLPixelFormatBGRA8Unorm ||
                                      from.pixelFormat == MTLPixelFormatRGBA16Float));
         if (!queue || !from || !texture || from.width != texture.width || from.height != texture.height ||
             from.textureType != MTLTextureType2D || texture.textureType != MTLTextureType2D ||
             !compatible ||
             from.device != texture.device || queue.device != texture.device ||
             (wait_event && (![wait_event conformsToProtocol:@protocol(MTLSharedEvent)] ||
                             (wait_event.device && wait_event.device != queue.device))))
            return OWN_MISMATCH;
         id<MTLCommandBuffer> commands = [queue commandBuffer];
         if (!commands)
            return OWN_FAILED;
         if (wait_event && wait_value > 0)
            [commands encodeWaitForEvent:wait_event value:wait_value];
         if (from.pixelFormat != texture.pixelFormat) {
            if (!draw_packed(queue, commands, from, texture))
               return OWN_FAILED;
         } else {
            id<MTLBlitCommandEncoder> blit = [commands blitCommandEncoder];
            if (!blit) return OWN_FAILED;
            [blit copyFromTexture:from toTexture:texture];
            [blit endEncoding];
         }
         if (event && signal_value > 0)
            [commands encodeSignalEvent:event value:signal_value];
         [commands addCompletedHandler:^(id<MTLCommandBuffer> completed) {
            double dt = completed.GPUEndTime - completed.GPUStartTime;
            uint64_t gpu_ns = (dt > 0.0 && completed.GPUStartTime > 0.0) ? (uint64_t)(dt * 1e9) : 0;
            done(done_context, completed.status == MTLCommandBufferStatusCompleted, gpu_ns);
         }];
         if (ready)
            ready(ready_context);
         [commands commit];
         return OWN_COMMITTED;
      } @catch (id thrown) {
         return OWN_FAILED;
      }
   }
}

// Zero-copy direct publish fence handoff: waits on `wait_event` (producer GPU completion) and
// optionally signals `event` (export GPU-sync reader event) with ZERO blit encoder and ZERO pixel
// copies. Returns OWN_COMMITTED if committed; otherwise neither `ready` nor `done` is called.
int
pvg_own_show_direct(void *opaque_queue, void *opaque_wait_event, uint64_t wait_value,
                    void *opaque_event, uint64_t signal_value, void (*ready)(void *context),
                    void *ready_context, void (*done)(void *context, bool completed, uint64_t gpu_ns),
                    void *done_context)
{
   id<MTLCommandQueue> queue = (__bridge id<MTLCommandQueue>)opaque_queue;
   id<MTLSharedEvent> wait_event = (__bridge id<MTLSharedEvent>)opaque_wait_event;
   id<MTLSharedEvent> event = (__bridge id<MTLSharedEvent>)opaque_event;
   @autoreleasepool {
      @try {
         if (!queue ||
             (wait_event && (![wait_event conformsToProtocol:@protocol(MTLSharedEvent)] ||
                             (wait_event.device && wait_event.device != queue.device))) ||
             (event && (![event conformsToProtocol:@protocol(MTLSharedEvent)] ||
                        (event.device && event.device != queue.device))))
            return OWN_MISMATCH;
         id<MTLCommandBuffer> commands = [queue commandBuffer];
         if (!commands)
            return OWN_FAILED;
         if (wait_event && wait_value > 0)
            [commands encodeWaitForEvent:wait_event value:wait_value];
         if (event && signal_value > 0)
            [commands encodeSignalEvent:event value:signal_value];
         [commands addCompletedHandler:^(id<MTLCommandBuffer> completed) {
            done(done_context, completed.status == MTLCommandBufferStatusCompleted, 0);
         }];
         if (ready)
            ready(ready_context);
         [commands commit];
         return OWN_COMMITTED;
      } @catch (id thrown) {
         return OWN_FAILED;
      }
   }
}

// Copies a picture in memory into a slot's surface, with the processor: `width` by `height`
// pixels of four bytes, blue first, rows with no gap. For the firmware's framebuffer
// (src/export/early.rs); the alpha byte, which a firmware leaves at 0,
// is written as opaque. `false` if the slot is not of that size.
bool
pvg_export_fill_slot(void *opaque, int32_t slot, const uint8_t *pixels, uint32_t width, uint32_t height)
{
   PVGExport *export = (__bridge PVGExport *)opaque;
   if (slot < 0 || (uint32_t)slot >= export->count || !pixels)
      return false;
   IOSurfaceRef surface = export->surfaces[slot];
   if (IOSurfaceGetWidth(surface) != width || IOSurfaceGetHeight(surface) != height ||
       IOSurfaceGetBytesPerElement(surface) != BYTES_PER_PIXEL)
      return false;
   if (IOSurfaceLock(surface, 0, NULL) != kIOReturnSuccess)
      return false;
   uint8_t *base = IOSurfaceGetBaseAddress(surface);
   size_t row = IOSurfaceGetBytesPerRow(surface);
   for (size_t y = 0; y < height; ++y) {
      const uint32_t *from = (const uint32_t *)(const void *)(pixels + y * (size_t)width * BYTES_PER_PIXEL);
      uint32_t *to = (uint32_t *)(void *)(base + y * row);
      for (size_t x = 0; x < width; ++x)
         to[x] = from[x] | 0xff000000u;
   }
   IOSurfaceUnlock(surface, 0, NULL);
   return true;
}
