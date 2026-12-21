// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//
// Empirical Metal + IOSurface + shader compiler + Metal 4 archive probe for verifying
// `guesthouse-pvg-host`'s Seatbelt sandbox (`T-JAIL-PVG`).

#import <Foundation/Foundation.h>
#import <IOSurface/IOSurface.h>
#import <Metal/Metal.h>
#include <dlfcn.h>
#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

typedef void (*mtl_set_shader_cache_path_fn)(CFStringRef path);

// Redirects Metal's per-process shader, frontend modules, and gpuarchiver caches to `cache_dir`
// via Metal.framework's `MTLSetShaderCachePath` when exported. Must be called strictly before
// `MTLCreateSystemDefaultDevice()` so `dispatch_once` cache paths bind to `cache_dir`.
bool
pvg_set_metal_shader_cache_path(const char *cache_dir)
{
   if (!cache_dir || !cache_dir[0])
      return false;
   mtl_set_shader_cache_path_fn fn =
      (mtl_set_shader_cache_path_fn)dlsym(RTLD_DEFAULT, "MTLSetShaderCachePath");
   if (!fn)
      return false;
   CFStringRef cf_path = CFStringCreateWithFileSystemRepresentation(kCFAllocatorDefault, cache_dir);
   if (!cf_path)
      return false;
   fn(cf_path);
   CFRelease(cf_path);
   return true;
}

static void
set_err(char *err, size_t err_len, NSString *msg)
{
   if (err && err_len > 0)
      snprintf(err, err_len, "%s", msg ? msg.UTF8String : "unknown error");
}

// Exercises Metal device creation, shader compilation (MTLCompilerService XPC), IOSurface-backed
// texture rendering on the GPU, pixel readback verification, and (when Metal 4 is supported)
// MTL4Compiler + MTL4PipelineDataSetSerializer archive persistence inside `cache_dir`.
//
// Returns true on success and writes a concise summary into `out_info` (if non-NULL).
// Returns false on failure and writes the reason into `err` (if non-NULL).
bool
pvg_metal_sandbox_probe(const char *cache_dir, char *out_info, size_t out_info_len,
                        char *err, size_t err_len)
{
   @autoreleasepool {
      id<MTLDevice> device = MTLCreateSystemDefaultDevice();
      if (!device || device.name.length == 0) {
         set_err(err, err_len, @"MTLCreateSystemDefaultDevice returned nil");
         return false;
      }

      id<MTLCommandQueue> queue = [device newCommandQueue];
      if (!queue) {
         set_err(err, err_len, @"newCommandQueue returned nil");
         return false;
      }

      const uint32_t width = 64, height = 64, bpp = 4;
      size_t row = IOSurfaceAlignProperty(kIOSurfaceBytesPerRow, (size_t)width * bpp);
      NSDictionary *props = @{
         (id)kIOSurfaceWidth : @(width),
         (id)kIOSurfaceHeight : @(height),
         (id)kIOSurfaceBytesPerElement : @(bpp),
         (id)kIOSurfaceBytesPerRow : @(row),
         (id)kIOSurfaceAllocSize : @(IOSurfaceAlignProperty(kIOSurfaceAllocSize, row * height)),
         (id)kIOSurfacePixelFormat : @((uint32_t)'BGRA'),
      };
      IOSurfaceRef surface = IOSurfaceCreate((__bridge CFDictionaryRef)props);
      if (!surface) {
         set_err(err, err_len, @"IOSurfaceCreate returned NULL");
         return false;
      }

      MTLTextureDescriptor *td =
         [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                            width:width
                                                           height:height
                                                        mipmapped:NO];
      td.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
      td.storageMode = MTLStorageModeShared;
      id<MTLTexture> tex = [device newTextureWithDescriptor:td iosurface:surface plane:0];
      if (!tex) {
         CFRelease(surface);
         set_err(err, err_len, @"newTextureWithDescriptor:iosurface: returned nil");
         return false;
      }

      NSString *src =
         @"#include <metal_stdlib>\n"
          "using namespace metal;\n"
          "vertex float4 probe_vs(uint vid [[vertex_id]]) {\n"
          "  const float2 pos[3] = { float2(-1.0, -1.0), float2(3.0, -1.0), float2(-1.0, 3.0) };\n"
          "  return float4(pos[vid], 0.0, 1.0);\n"
          "}\n"
          "fragment float4 probe_fs() {\n"
          "  return float4(0.25, 0.50, 0.75, 1.0);\n"
          "}\n";
      NSError *error = nil;
      id<MTLLibrary> lib = [device newLibraryWithSource:src options:nil error:&error];
      if (!lib) {
         CFRelease(surface);
         set_err(err, err_len,
                 [NSString stringWithFormat:@"newLibraryWithSource failed: %@", error.localizedDescription]);
         return false;
      }

      MTLRenderPipelineDescriptor *rpd = [MTLRenderPipelineDescriptor new];
      rpd.vertexFunction = [lib newFunctionWithName:@"probe_vs"];
      rpd.fragmentFunction = [lib newFunctionWithName:@"probe_fs"];
      rpd.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
      id<MTLRenderPipelineState> pso = [device newRenderPipelineStateWithDescriptor:rpd error:&error];
      if (!pso) {
         CFRelease(surface);
         set_err(err, err_len,
                 [NSString stringWithFormat:@"newRenderPipelineState failed: %@", error.localizedDescription]);
         return false;
      }

      id<MTLCommandBuffer> cb = [queue commandBuffer];
      MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
      rp.colorAttachments[0].texture = tex;
      rp.colorAttachments[0].loadAction = MTLLoadActionClear;
      rp.colorAttachments[0].storeAction = MTLStoreActionStore;
      rp.colorAttachments[0].clearColor = MTLClearColorMake(0.0, 0.0, 0.0, 1.0);
      id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
      if (!enc) {
         CFRelease(surface);
         set_err(err, err_len, @"renderCommandEncoderWithDescriptor returned nil");
         return false;
      }
      [enc setRenderPipelineState:pso];
      [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
      [enc endEncoding];
      [cb commit];
      [cb waitUntilCompleted];
      if (cb.status != MTLCommandBufferStatusCompleted) {
         CFRelease(surface);
         set_err(err, err_len,
                 [NSString stringWithFormat:@"commandBuffer status=%ld err=%@", (long)cb.status,
                                            cb.error.localizedDescription]);
         return false;
      }

      if (IOSurfaceLock(surface, kIOSurfaceLockReadOnly, NULL) != kIOReturnSuccess) {
         CFRelease(surface);
         set_err(err, err_len, @"IOSurfaceLock failed");
         return false;
      }
      const uint8_t *base = IOSurfaceGetBaseAddress(surface);
      size_t stride = IOSurfaceGetBytesPerRow(surface);
      const uint8_t *px = base + 32 * stride + 32 * 4;
      uint8_t b = px[0], g = px[1], r = px[2], a = px[3];
      IOSurfaceUnlock(surface, kIOSurfaceLockReadOnly, NULL);
      CFRelease(surface);

      if (abs((int)b - 191) > 2 || abs((int)g - 128) > 2 || abs((int)r - 64) > 2 || a != 255) {
         set_err(err, err_len,
                 [NSString stringWithFormat:@"unexpected rendered BGRA pixel (%u,%u,%u,%u)", b, g, r, a]);
         return false;
      }

      bool mtl4_archive_ok = false;
      if (@available(macOS 26.0, *)) {
         if (cache_dir && cache_dir[0] && [device supportsFamily:MTLGPUFamilyMetal4]) {
            MTL4PipelineDataSetSerializerDescriptor *sd = [MTL4PipelineDataSetSerializerDescriptor new];
            sd.configuration = MTL4PipelineDataSetSerializerConfigurationCaptureBinaries;
            id<MTL4PipelineDataSetSerializer> serializer =
               [device newPipelineDataSetSerializerWithDescriptor:sd];
            MTL4CompilerDescriptor *cd = [MTL4CompilerDescriptor new];
            cd.label = @"pvg-sandbox-probe";
            cd.pipelineDataSetSerializer = serializer;
            id<MTL4Compiler> compiler = [device newCompilerWithDescriptor:cd error:&error];
            if (!compiler) {
               set_err(err, err_len,
                       [NSString stringWithFormat:@"MTL4Compiler create failed: %@",
                                                  error.localizedDescription]);
               return false;
            }
            MTL4LibraryFunctionDescriptor *vs = [MTL4LibraryFunctionDescriptor new];
            vs.library = lib;
            vs.name = @"probe_vs";
            MTL4LibraryFunctionDescriptor *fs = [MTL4LibraryFunctionDescriptor new];
            fs.library = lib;
            fs.name = @"probe_fs";
            MTL4RenderPipelineDescriptor *m4d = [MTL4RenderPipelineDescriptor new];
            m4d.vertexFunctionDescriptor = vs;
            m4d.fragmentFunctionDescriptor = fs;
            m4d.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
            id<MTLRenderPipelineState> m4pso = [compiler newRenderPipelineStateWithDescriptor:m4d
                                                                       compilerTaskOptions:nil
                                                                                     error:&error];
            if (!m4pso) {
               set_err(err, err_len,
                       [NSString stringWithFormat:@"MTL4 render pipeline failed: %@",
                                                  error.localizedDescription]);
               return false;
            }
            NSURL *archiveURL = [[NSURL fileURLWithPath:@(cache_dir) isDirectory:YES]
               URLByAppendingPathComponent:@"probe.mtl4archive"];
            if (![serializer serializeAsArchiveAndFlushToURL:archiveURL error:&error]) {
               set_err(err, err_len,
                       [NSString stringWithFormat:@"MTL4 serializeAsArchive failed: %@",
                                                  error.localizedDescription]);
               return false;
            }
            id<MTL4Archive> reopened = [device newArchiveWithURL:archiveURL error:&error];
            if (!reopened) {
               set_err(err, err_len,
                       [NSString stringWithFormat:@"MTL4 newArchiveWithURL failed: %@",
                                                  error.localizedDescription]);
               return false;
            }
            mtl4_archive_ok = true;
         }
      }

      if (out_info && out_info_len > 0) {
         snprintf(out_info, out_info_len, "device=%s bgra=(%u,%u,%u,%u) mtl4_archive=%s",
                  device.name.UTF8String, b, g, r, a, mtl4_archive_ok ? "ok" : "skipped");
      }
      return true;
   }
}
