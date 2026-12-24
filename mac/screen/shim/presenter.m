/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#import "screen_objc.h"

#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <IOSurface/IOSurface.h>
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>
#import <os/lock.h>

static NSString *const kSurfaceShaderSource =
    @"#include <metal_stdlib>\n"
    @"using namespace metal;\n"
    @"struct VertexOut {\n"
    @"    float4 position [[position]];\n"
    @"    float2 uv;\n"
    @"};\n"
    @"vertex VertexOut fullscreenVertex(uint vid [[vertex_id]]) {\n"
    @"    float2 pos[3] = { float2(-1.0, -1.0), float2(3.0, -1.0), float2(-1.0, 3.0) };\n"
    @"    float2 uv[3]  = { float2(0.0, 1.0),   float2(2.0, 1.0),  float2(0.0, -1.0) };\n"
    @"    VertexOut out;\n"
    @"    out.position = float4(pos[vid], 0.0, 1.0);\n"
    @"    out.uv = uv[vid];\n"
    @"    return out;\n"
    @"}\n"
    @"fragment half4 sampleSurface(VertexOut in [[stage_in]],\n"
    @"                             texture2d<float> surfaceTex [[texture(0)]],\n"
    @"                             constant float4 &crop [[buffer(0)]], sampler samp [[sampler(0)]]) {\n"
    @"    float2 size = float2(surfaceTex.get_width(), surfaceTex.get_height());\n"
    @"    float2 xy = clamp(in.uv * crop.zw, float2(0.5), crop.zw - 0.5);\n"
    @"    float4 color = surfaceTex.sample(samp, (crop.xy + xy) / size);\n"
    @"    return half4(half3(color.rgb), 1.0h);\n"
    @"}\n"
    @"vertex VertexOut cursorVertex(uint vid [[vertex_id]], constant float4 &rect [[buffer(0)]]) {\n"
    @"    float2 pos[4] = {\n"
    @"        float2(rect.x, rect.y), float2(rect.z, rect.y),\n"
    @"        float2(rect.x, rect.w), float2(rect.z, rect.w)\n"
    @"    };\n"
    @"    float2 uv[4] = { float2(0.0, 0.0), float2(1.0, 0.0), float2(0.0, 1.0), float2(1.0, 1.0) };\n"
    @"    VertexOut out;\n"
    @"    out.position = float4(pos[vid], 0.0, 1.0);\n"
    @"    out.uv = uv[vid];\n"
    @"    return out;\n"
    @"}\n"
    @"static float3 srgbToLinear(float3 s) {\n"
    @"    float3 lo = s / 12.92;\n"
    @"    float3 hi = pow(max((s + 0.055) / 1.055, float3(0.0)), float3(2.4));\n"
    @"    return select(hi, lo, s <= 0.04045);\n"
    @"}\n"
    @"static float3 linearToPQ(float3 lin) {\n"
    @"    float3 y = clamp(lin * 0.0203, 0.0, 1.0);\n"
    @"    float3 ym = pow(y, float3(0.1593017578125));\n"
    @"    return pow((0.8359375 + 18.8515625 * ym) / (1.0 + 18.6875 * ym), float3(78.84375));\n"
    @"}\n"
    @"fragment half4 sampleCursor(VertexOut in [[stage_in]],\n"
    @"                            texture2d<float> cursorTex [[texture(0)]],\n"
    @"                            sampler samp [[sampler(0)]],\n"
    @"                            constant uint &colorMode [[buffer(1)]]) {\n"
    @"    float4 c = cursorTex.sample(samp, in.uv);\n"
    @"    if (colorMode != 0u && c.a > 1e-4) {\n"
    @"        float3 srgb = clamp(c.rgb / c.a, 0.0, 1.0);\n"
    @"        float3 lin = srgbToLinear(srgb);\n"
    @"        float3 outRgb = (colorMode == 2u) ? linearToPQ(lin) : lin;\n"
    @"        c.rgb = outRgb * c.a;\n"
    @"    }\n"
    @"    return half4(c);\n"
    @"}\n";

uint32_t gh_screen_metal_drawable_count(void) {
    const char *env = getenv("GUESTHOUSE_SCREEN_DRAWABLES");
    if (env && strcmp(env, "3") == 0) return 3;
    return 2;
}

bool gh_screen_metal_vsync_enabled(void) {
    const char *env = getenv("GUESTHOUSE_SCREEN_VSYNC");
    if (!env) return false;
    return strcmp(env, "1") == 0 || strcasecmp(env, "true") == 0 || strcasecmp(env, "on") == 0;
}

@implementation GHAppTarget
@end

@interface GHMetalPresenter ()
@property (nonatomic, strong) id<MTLDevice> device;
@property (nonatomic, strong) id<MTLCommandQueue> queue;
@property (nonatomic, strong) id<MTLSamplerState> sampler;
@property (nonatomic, strong) id<MTLRenderPipelineState> sdrPipeline;
@property (nonatomic, strong) id<MTLRenderPipelineState> hdrPipeline;
@property (nonatomic, strong) id<MTLRenderPipelineState> cursorSdrPipeline;
@property (nonatomic, strong) id<MTLRenderPipelineState> cursorHdrPipeline;
@property (nonatomic, assign) GHPixelFormat currentFormat;
@end

@implementation GHMetalPresenter {
    os_unfair_lock _slotsLock;
    uint32_t _slotGeneration;
    NSMutableArray *_slotTextures;

    os_unfair_lock _cursorLock;
    BOOL _cursorEnabled;
    BOOL _cursorShown;
    int32_t _cursorX;
    int32_t _cursorY;
    uint32_t _cursorW;
    uint32_t _cursorH;
    uint32_t _cursorHotX;
    uint32_t _cursorHotY;
    id<MTLTexture> _cursorTexture;
}

static MTLPixelFormat mtl_format_for(GHPixelFormat fmt) {
    switch (fmt) {
    case GH_FMT_BGRA8:
        return MTLPixelFormatBGRA8Unorm;
    case GH_FMT_PQ10:
        return MTLPixelFormatBGR10A2Unorm;
    case GH_FMT_RGHA16F:
        return MTLPixelFormatRGBA16Float;
    }
    return MTLPixelFormatBGRA8Unorm;
}

static id<MTLRenderPipelineState> make_pipeline(
    id<MTLDevice> device,
    id<MTLFunction> vert,
    id<MTLFunction> frag,
    MTLPixelFormat fmt,
    BOOL premultBlend
) {
    MTLRenderPipelineDescriptor *desc = [[MTLRenderPipelineDescriptor alloc] init];
    desc.vertexFunction = vert;
    desc.fragmentFunction = frag;
    desc.colorAttachments[0].pixelFormat = fmt;
    if (premultBlend) {
        desc.colorAttachments[0].blendingEnabled = YES;
        desc.colorAttachments[0].rgbBlendOperation = MTLBlendOperationAdd;
        desc.colorAttachments[0].alphaBlendOperation = MTLBlendOperationAdd;
        desc.colorAttachments[0].sourceRGBBlendFactor = MTLBlendFactorOne;
        desc.colorAttachments[0].destinationRGBBlendFactor = MTLBlendFactorOneMinusSourceAlpha;
        desc.colorAttachments[0].sourceAlphaBlendFactor = MTLBlendFactorOne;
        desc.colorAttachments[0].destinationAlphaBlendFactor = MTLBlendFactorOneMinusSourceAlpha;
    }
    return [device newRenderPipelineStateWithDescriptor:desc error:nil];
}

+ (void)applyColorFormat:(GHPixelFormat)fmt toMetalLayer:(CAMetalLayer *)layer {
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    layer.opaque = YES;
    if (fmt == GH_FMT_RGHA16F) {
        layer.pixelFormat = MTLPixelFormatRGBA16Float;
        CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceExtendedLinearSRGB);
        layer.colorspace = cs;
        if (cs) CGColorSpaceRelease(cs);
        layer.preferredDynamicRange = CADynamicRangeHigh;
        layer.wantsExtendedDynamicRangeContent = YES;
        layer.EDRMetadata = nil;
    } else if (fmt == GH_FMT_PQ10) {
        layer.pixelFormat = MTLPixelFormatRGBA16Float;
        CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceITUR_2100_PQ);
        layer.colorspace = cs;
        if (cs) CGColorSpaceRelease(cs);
        layer.preferredDynamicRange = CADynamicRangeHigh;
        layer.wantsExtendedDynamicRangeContent = YES;
        layer.EDRMetadata = [CAEDRMetadata HDR10MetadataWithDisplayInfo:nil
                                                            contentInfo:nil
                                                     opticalOutputScale:10000.0f];
    } else {
        layer.pixelFormat = MTLPixelFormatBGRA8Unorm;
        CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        layer.colorspace = cs;
        if (cs) CGColorSpaceRelease(cs);
        layer.preferredDynamicRange = CADynamicRangeStandard;
        layer.wantsExtendedDynamicRangeContent = NO;
        layer.EDRMetadata = nil;
    }
    [CATransaction commit];
}

+ (void)configureMetalLayer:(CAMetalLayer *)layer device:(id<MTLDevice>)device format:(GHPixelFormat)fmt {
    layer.device = device;
    layer.framebufferOnly = YES;
    layer.opaque = YES;
    layer.cornerRadius = 0.0;
    layer.masksToBounds = NO;
    layer.maximumDrawableCount = gh_screen_metal_drawable_count();
    layer.presentsWithTransaction = NO;
    layer.displaySyncEnabled = gh_screen_metal_vsync_enabled();
    layer.allowsNextDrawableTimeout = YES;
    CGColorRef black = CGColorCreateSRGB(0.0, 0.0, 0.0, 1.0);
    layer.backgroundColor = black;
    if (black) CGColorRelease(black);
    layer.actions = @{
        @"contents": [NSNull null],
        @"bounds": [NSNull null],
        @"position": [NSNull null],
        @"drawableSize": [NSNull null],
        @"hidden": [NSNull null],
    };
    [self applyColorFormat:fmt toMetalLayer:layer];
}

- (nullable instancetype)initWithParentLayer:(CALayer *)parentLayer {
    self = [super init];
    if (!self) return nil;
    _slotsLock = OS_UNFAIR_LOCK_INIT;
    _cursorLock = OS_UNFAIR_LOCK_INIT;
    _slotTextures = [[NSMutableArray alloc] init];
    _currentFormat = GH_FMT_BGRA8;

    CALayer *pic = [CALayer layer];
    CGColorRef black = CGColorCreateSRGB(0.0, 0.0, 0.0, 1.0);
    pic.backgroundColor = black;
    if (black) CGColorRelease(black);
    pic.contentsGravity = kCAGravityResizeAspect;
    pic.opaque = YES;
    pic.autoresizingMask = kCALayerWidthSizable | kCALayerHeightSizable;
    pic.actions = @{
        @"contents": [NSNull null],
        @"bounds": [NSNull null],
        @"position": [NSNull null],
        @"hidden": [NSNull null],
        @"preferredDynamicRange": [NSNull null],
    };
    _pictureLayer = pic;

    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (dev) {
        id<MTLCommandQueue> q = [dev newCommandQueue];
        id<MTLLibrary> lib = [dev newLibraryWithSource:kSurfaceShaderSource options:nil error:nil];
        id<MTLFunction> vert = [lib newFunctionWithName:@"fullscreenVertex"];
        id<MTLFunction> frag = [lib newFunctionWithName:@"sampleSurface"];
        id<MTLFunction> curVert = [lib newFunctionWithName:@"cursorVertex"];
        id<MTLFunction> curFrag = [lib newFunctionWithName:@"sampleCursor"];
        MTLSamplerDescriptor *sd = [[MTLSamplerDescriptor alloc] init];
        sd.minFilter = MTLSamplerMinMagFilterLinear;
        sd.magFilter = MTLSamplerMinMagFilterLinear;
        sd.sAddressMode = MTLSamplerAddressModeClampToEdge;
        sd.tAddressMode = MTLSamplerAddressModeClampToEdge;
        id<MTLSamplerState> samp = [dev newSamplerStateWithDescriptor:sd];
        id<MTLRenderPipelineState> sdr = (vert && frag) ? make_pipeline(dev, vert, frag, MTLPixelFormatBGRA8Unorm, NO) : nil;
        id<MTLRenderPipelineState> hdr = (vert && frag) ? make_pipeline(dev, vert, frag, MTLPixelFormatRGBA16Float, NO) : nil;
        id<MTLRenderPipelineState> curSdr = (curVert && curFrag) ? make_pipeline(dev, curVert, curFrag, MTLPixelFormatBGRA8Unorm, YES) : nil;
        id<MTLRenderPipelineState> curHdr = (curVert && curFrag) ? make_pipeline(dev, curVert, curFrag, MTLPixelFormatRGBA16Float, YES) : nil;

        if (q && samp && sdr && hdr) {
            _device = dev;
            _queue = q;
            _sampler = samp;
            _sdrPipeline = sdr;
            _hdrPipeline = hdr;
            _cursorSdrPipeline = curSdr;
            _cursorHdrPipeline = curHdr;

            CAMetalLayer *ml = [CAMetalLayer layer];
            [GHMetalPresenter configureMetalLayer:ml device:dev format:GH_FMT_BGRA8];
            ml.autoresizingMask = kCALayerWidthSizable | kCALayerHeightSizable;
            ml.hidden = YES;
            _metalLayer = ml;
        }
    }

    if (parentLayer) {
        pic.frame = parentLayer.bounds;
        [parentLayer addSublayer:pic];
        if (_metalLayer) {
            _metalLayer.frame = parentLayer.bounds;
            [parentLayer addSublayer:_metalLayer];
        }
    }
    return self;
}

- (GHPixelFormat)updateSlotsGeneration:(uint32_t)gen width:(uint32_t)w height:(uint32_t)h count:(uint32_t)cnt surfaces:(IOSurfaceRef const *)surfaces {
    GHPixelFormat fmt = (cnt > 0 && surfaces && surfaces[0]) ? gh_screen_detect_surface_format(surfaces[0]) : GH_FMT_BGRA8;
    NSMutableArray *next = [NSMutableArray arrayWithCapacity:cnt];
    if (w > 0 && h > 0 && _device) {
        MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:mtl_format_for(fmt)
                                                                                      width:w
                                                                                     height:h
                                                                                  mipmapped:NO];
        desc.usage = MTLTextureUsageShaderRead;
        desc.storageMode = MTLStorageModeShared;
        for (uint32_t i = 0; i < cnt; i++) {
            id<MTLTexture> tex = surfaces[i] ? [_device newTextureWithDescriptor:desc iosurface:surfaces[i] plane:0] : nil;
            [next addObject:(id)tex ?: [NSNull null]];
        }
    } else {
        for (uint32_t i = 0; i < cnt; i++) {
            [next addObject:[NSNull null]];
        }
    }

    os_unfair_lock_lock(&_slotsLock);
    _slotGeneration = gen;
    _slotTextures = next;
    BOOL fmtChanged = (_currentFormat != fmt);
    _currentFormat = fmt;
    os_unfair_lock_unlock(&_slotsLock);

    if (fmtChanged && _metalLayer) {
        CAMetalLayer *ml = _metalLayer;
        void (^notify)(void) = self.onDisplayStateChanged;
        dispatch_async(dispatch_get_main_queue(), ^{
            [GHMetalPresenter applyColorFormat:fmt toMetalLayer:ml];
            if (notify) notify();
        });
    }
    return fmt;
}

- (void)setMetalCursorEnabled:(BOOL)enabled {
    os_unfair_lock_lock(&_cursorLock);
    BOOL changed = (_cursorEnabled != enabled);
    _cursorEnabled = enabled;
    os_unfair_lock_unlock(&_cursorLock);
    if (changed && self.onDisplayStateChanged) {
        void (^notify)(void) = self.onDisplayStateChanged;
        dispatch_async(dispatch_get_main_queue(), ^{ notify(); });
    }
}

- (BOOL)metalCursorEnabled {
    os_unfair_lock_lock(&_cursorLock);
    BOOL enabled = _cursorEnabled;
    os_unfair_lock_unlock(&_cursorLock);
    return enabled;
}

- (void)updateCursorGlyphWidth:(uint32_t)w height:(uint32_t)h hotX:(uint32_t)hx hotY:(uint32_t)hy bgra:(const uint8_t *)pixels bytes:(size_t)len {
    size_t need = (size_t)w * (size_t)h * 4u;
    // 256 from the guest, and an outline.
    if (!_device || w == 0 || h == 0 || w > 512 || h > 512 || !pixels || len < need) return;
    @autoreleasepool {
        MTLTextureDescriptor *desc =
            [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                               width:w
                                                              height:h
                                                           mipmapped:NO];
        desc.usage = MTLTextureUsageShaderRead;
        desc.storageMode = MTLStorageModeShared;
        id<MTLTexture> tex = [_device newTextureWithDescriptor:desc];
        if (!tex) return;
        [tex replaceRegion:MTLRegionMake2D(0, 0, w, h) mipmapLevel:0 withBytes:pixels bytesPerRow:(NSUInteger)w * 4u];
        os_unfair_lock_lock(&_cursorLock);
        _cursorTexture = tex;
        _cursorW = w;
        _cursorH = h;
        _cursorHotX = hx;
        _cursorHotY = hy;
        os_unfair_lock_unlock(&_cursorLock);
    }
}

- (void)updateCursorPositionX:(int32_t)x y:(int32_t)y shown:(BOOL)shown {
    os_unfair_lock_lock(&_cursorLock);
    _cursorX = x;
    _cursorY = y;
    _cursorShown = shown;
    os_unfair_lock_unlock(&_cursorLock);
}

- (void)clearSlots {
    os_unfair_lock_lock(&_slotsLock);
    _slotGeneration = 0;
    [_slotTextures removeAllObjects];
    os_unfair_lock_unlock(&_slotsLock);
}

- (nullable id<MTLTexture>)textureAtSlot:(uint32_t)slot generation:(uint32_t)gen {
    os_unfair_lock_lock(&_slotsLock);
    id entry = nil;
    if (gen == _slotGeneration && slot < _slotTextures.count) {
        entry = _slotTextures[slot];
    }
    os_unfair_lock_unlock(&_slotsLock);
    return [entry isKindOfClass:[NSNull class]] ? nil : entry;
}

- (BOOL)presentLayerSurface:(nullable IOSurfaceRef)surface format:(GHPixelFormat)fmt {
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    self.pictureLayer.preferredDynamicRange =
        (fmt == GH_FMT_RGHA16F || fmt == GH_FMT_PQ10) ? CADynamicRangeHigh : CADynamicRangeStandard;
    self.pictureLayer.hidden = NO;
    if (self.metalLayer) {
        self.metalLayer.hidden = YES;
    }
    self.pictureLayer.contents = (__bridge id)surface;
    [CATransaction commit];
    [CATransaction flush];
    if (self.onDisplayStateChanged) {
        void (^notify)(void) = self.onDisplayStateChanged;
        if ([NSThread isMainThread]) notify();
        else dispatch_async(dispatch_get_main_queue(), ^{ notify(); });
    }
    return YES;
}

- (void)showMetalLayer {
    if (!_metalLayer.hidden) return;
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    _metalLayer.hidden = NO;
    _pictureLayer.hidden = YES;
    _pictureLayer.contents = nil;
    [CATransaction commit];
    [CATransaction flush];
    if (self.onDisplayStateChanged) self.onDisplayStateChanged();
}

- (BOOL)presentMetalSlot:(uint32_t)slot
              generation:(uint32_t)gen
               waitValue:(uint64_t)waitValue
            missingEvent:(bool *)missingEvent
                hostTime:(uint64_t)hostTime
             onCompleted:(void (*)(void *, uint32_t, uint32_t))onCompleted
             onPresented:(const GHScreenPresented *)onPresented
                   cbCtx:(void *)cbCtx
{
    @autoreleasepool {
        // Take one strong snapshot for both the guard and the encoded wait.
        id<MTLSharedEvent> event = waitValue ? self.sharedEvent : nil;
        *missingEvent = waitValue && !event;
        if (*missingEvent) return NO;
        if (!_metalLayer || !_queue) return NO;
        id<MTLTexture> tex = [self textureAtSlot:slot generation:gen];
        if (!tex) return NO;

        // A single command buffer and a single completion own the rmframes slot
        // across every window. Targets are immutable snapshots from AppKit.
        NSArray<GHAppTarget *> *targets = self.appTargets;
        if (targets) {
            id<MTLCommandBuffer> batch = [_queue commandBuffer];
            if (!batch) return NO;
            if (event) [batch encodeWaitForEvent:event value:waitValue];
            for (GHAppTarget *target in targets) {
                if (targets != self.appTargets) break;
                CGRect rect = target.crop;
                if (target.screen.width != tex.width || target.screen.height != tex.height ||
                    rect.origin.x < 0 || rect.origin.y < 0 || rect.size.width < 1 || rect.size.height < 1 ||
                    CGRectGetMaxX(rect) > tex.width || CGRectGetMaxY(rect) > tex.height) continue;
                id<CAMetalDrawable> draw = [target.layer nextDrawable];
                // The main thread can resize this layer after we take the target snapshot.
                if (!draw || draw.texture.width > rect.size.width || draw.texture.height > rect.size.height)
                    continue;
                MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
                pass.colorAttachments[0].texture = draw.texture;
                pass.colorAttachments[0].loadAction = MTLLoadActionDontCare;
                pass.colorAttachments[0].storeAction = MTLStoreActionStore;
                id<MTLRenderCommandEncoder> enc = [batch renderCommandEncoderWithDescriptor:pass];
                float crop[] = {rect.origin.x, rect.origin.y, rect.size.width, rect.size.height};
                [enc setRenderPipelineState:_sdrPipeline];
                [enc setFragmentBytes:crop length:sizeof crop atIndex:0];
                [enc setFragmentTexture:tex atIndex:0];
                [enc setFragmentSamplerState:_sampler atIndex:0];
                [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
                [enc endEncoding];
                [batch presentDrawable:draw];
            }
            [batch addCompletedHandler:^(id<MTLCommandBuffer> cb) {
                (void)cb;
                if (onCompleted) onCompleted(cbCtx, gen, slot);
            }];
            [batch commit];
            return YES;
        }

        CGSize dsize = _metalLayer.drawableSize;
        if (dsize.width < 1 || dsize.height < 1) return NO;
        if (_metalLayer.hidden) {
            dispatch_async(dispatch_get_main_queue(), ^{
                [self showMetalLayer];
            });
        }

        id<CAMetalDrawable> drawable = [_metalLayer nextDrawable];
        id<MTLCommandBuffer> cmd = [_queue commandBuffer];
        if (!drawable || !cmd) return NO;

        if (event) {
            [cmd encodeWaitForEvent:event value:waitValue];
        }

        double pw = (double)tex.width, ph = (double)tex.height;
        double dw = (double)drawable.texture.width, dh = (double)drawable.texture.height;
        double scale = MIN(dw / pw, dh / ph);
        double vw = pw * scale, vh = ph * scale;
        double vx = (dw - vw) * 0.5, vy = (dh - vh) * 0.5;
        BOOL exactFill = (vx < 0.5 && vy < 0.5 && fabs(vw - dw) < 0.5 && fabs(vh - dh) < 0.5);

        MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
        pass.colorAttachments[0].texture = drawable.texture;
        pass.colorAttachments[0].loadAction = exactFill ? MTLLoadActionDontCare : MTLLoadActionClear;
        pass.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1);
        pass.colorAttachments[0].storeAction = MTLStoreActionStore;

        id<MTLRenderCommandEncoder> enc = [cmd renderCommandEncoderWithDescriptor:pass];
        if (!enc) return NO;
        BOOL isHdrLayer = (_metalLayer.pixelFormat == MTLPixelFormatRGBA16Float);
        id<MTLRenderPipelineState> pipe = isHdrLayer ? _hdrPipeline : _sdrPipeline;
        [enc setRenderPipelineState:pipe];
        [enc setViewport:(MTLViewport){ vx, vy, vw, vh, 0.0, 1.0 }];
        float full[] = {0, 0, (float)pw, (float)ph};
        [enc setFragmentBytes:full length:sizeof full atIndex:0];
        [enc setFragmentTexture:tex atIndex:0];
        [enc setFragmentSamplerState:_sampler atIndex:0];
        [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];

        // Composite the guest hardware cursor inside the same Metal pass when fullscreen or
        // pointer-captured so AppKit never overlays or updates a cursor view above Direct-to-Display.
        BOOL curOn = NO, curShown = NO;
        int32_t curX = 0, curY = 0;
        uint32_t curW = 0, curH = 0, curHx = 0, curHy = 0;
        id<MTLTexture> curTex = nil;
        os_unfair_lock_lock(&_cursorLock);
        curOn = _cursorEnabled;
        curShown = _cursorShown;
        curX = _cursorX;
        curY = _cursorY;
        curW = _cursorW;
        curH = _cursorH;
        curHx = _cursorHotX;
        curHy = _cursorHotY;
        curTex = _cursorTexture;
        os_unfair_lock_unlock(&_cursorLock);
        id<MTLRenderPipelineState> curPipe = isHdrLayer ? _cursorHdrPipeline : _cursorSdrPipeline;
        if (curOn && curShown && curTex && curPipe && curW > 0 && curH > 0 && pw > 0.0 && ph > 0.0) {
            float x0 = 2.0f * (float)((double)(curX - (int32_t)curHx) / pw) - 1.0f;
            float x1 = 2.0f * (float)((double)(curX - (int32_t)curHx + (int32_t)curW) / pw) - 1.0f;
            float yTop = 1.0f - 2.0f * (float)((double)(curY - (int32_t)curHy) / ph);
            float yBot = 1.0f - 2.0f * (float)((double)(curY - (int32_t)curHy + (int32_t)curH) / ph);
            float rectNdc[4] = { x0, yTop, x1, yBot };
            uint32_t colorMode = 0u;
            if (isHdrLayer) {
                os_unfair_lock_lock(&_slotsLock);
                GHPixelFormat curFmt = _currentFormat;
                os_unfair_lock_unlock(&_slotsLock);
                colorMode = (curFmt == GH_FMT_PQ10) ? 2u : 1u;
            }
            [enc setRenderPipelineState:curPipe];
            [enc setVertexBytes:rectNdc length:sizeof(rectNdc) atIndex:0];
            [enc setFragmentTexture:curTex atIndex:0];
            [enc setFragmentSamplerState:_sampler atIndex:0];
            [enc setFragmentBytes:&colorMode length:sizeof(colorMode) atIndex:1];
            [enc drawPrimitives:MTLPrimitiveTypeTriangleStrip vertexStart:0 vertexCount:4];
        }
        [enc endEncoding];

        if (onPresented) {
            // The caller's stack and the rmframes slot can both be gone by presentation.
            GHScreenPresented frame = *onPresented;
            [drawable addPresentedHandler:^(id<MTLDrawable> d) {
                frame.notify(cbCtx, hostTime, frame.stream, frame.sequence, d.presentedTime);
            }];
        }
        [cmd addCompletedHandler:^(id<MTLCommandBuffer> _Nonnull cb) {
            (void)cb;
            if (onCompleted) onCompleted(cbCtx, gen, slot);
        }];
        [cmd presentDrawable:drawable];
        [cmd commit];
        return YES;
    }
}

- (void)clear {
    [self presentLayerSurface:NULL format:GH_FMT_BGRA8];
    @autoreleasepool {
        if (!_metalLayer || _metalLayer.hidden || !_queue) return;
        if (_metalLayer.drawableSize.width < 1 || _metalLayer.drawableSize.height < 1) return;
        id<CAMetalDrawable> drawable = [_metalLayer nextDrawable];
        id<MTLCommandBuffer> cmd = [_queue commandBuffer];
        if (!drawable || !cmd) return;
        MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
        pass.colorAttachments[0].texture = drawable.texture;
        pass.colorAttachments[0].loadAction = MTLLoadActionClear;
        pass.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1);
        pass.colorAttachments[0].storeAction = MTLStoreActionStore;
        id<MTLRenderCommandEncoder> enc = [cmd renderCommandEncoderWithDescriptor:pass];
        [enc endEncoding];
        [cmd presentDrawable:drawable];
        [cmd commit];
    }
}

@end

GHPixelFormat gh_screen_detect_surface_format(IOSurfaceRef surface) {
    if (!surface) return GH_FMT_BGRA8;
    uint32_t fmt = IOSurfaceGetPixelFormat(surface);
    if (fmt == 0x52476841u) return GH_FMT_RGHA16F;
    if (fmt == 0x6c313072u) return GH_FMT_PQ10;
    return GH_FMT_BGRA8;
}

int gh_screen_test_missing_event(void) {
    @autoreleasepool {
        GHMetalPresenter *p = [[GHMetalPresenter alloc] initWithParentLayer:nil];
        bool missing = false;
        BOOL ok = [p presentMetalSlot:0 generation:1 waitValue:42 missingEvent:&missing
                             hostTime:0 onCompleted:NULL onPresented:NULL cbCtx:NULL];
        return !ok && missing ? 0 : -1;
    }
}

int gh_screen_test_rgha_edr_and_metal(void) {
    @autoreleasepool {
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        if (!dev) return 0;
        GHMetalPresenter *p = [[GHMetalPresenter alloc] initWithParentLayer:nil];
        if (!p || !p.metalLayer) return -1;
        if (!p.metalLayer.framebufferOnly || !p.metalLayer.isOpaque || p.metalLayer.displaySyncEnabled) return -2;
        if (p.metalLayer.maximumDrawableCount != gh_screen_metal_drawable_count()) return -21;
        if (p.metalLayer.wantsExtendedDynamicRangeContent) return -22;
        if (p.metalLayer.pixelFormat != MTLPixelFormatBGRA8Unorm) return -3;

        NSDictionary *props = @{
            (__bridge NSString *)kIOSurfaceWidth: @32,
            (__bridge NSString *)kIOSurfaceHeight: @32,
            (__bridge NSString *)kIOSurfaceBytesPerElement: @8,
            (__bridge NSString *)kIOSurfaceBytesPerRow: @(32 * 8),
            (__bridge NSString *)kIOSurfaceAllocSize: @(32 * 32 * 8),
            (__bridge NSString *)kIOSurfacePixelFormat: @((uint32_t)0x52476841u),
        };
        IOSurfaceRef rgha = IOSurfaceCreate((__bridge CFDictionaryRef)props);
        if (!rgha) return -4;
        if (gh_screen_detect_surface_format(rgha) != GH_FMT_RGHA16F) {
            CFRelease(rgha);
            return -5;
        }
        [GHMetalPresenter configureMetalLayer:p.metalLayer device:dev format:GH_FMT_RGHA16F];
        BOOL ok = (p.metalLayer.pixelFormat == MTLPixelFormatRGBA16Float &&
                   p.metalLayer.wantsExtendedDynamicRangeContent &&
                   [p.metalLayer.preferredDynamicRange isEqualToString:CADynamicRangeHigh] &&
                   CFEqual(CGColorSpaceGetName(p.metalLayer.colorspace), kCGColorSpaceExtendedLinearSRGB) &&
                   p.metalLayer.EDRMetadata == nil);

        NSDictionary *pqProps = @{
            (__bridge NSString *)kIOSurfaceWidth: @32,
            (__bridge NSString *)kIOSurfaceHeight: @32,
            (__bridge NSString *)kIOSurfaceBytesPerElement: @4,
            (__bridge NSString *)kIOSurfaceBytesPerRow: @(32 * 4),
            (__bridge NSString *)kIOSurfaceAllocSize: @(32 * 32 * 4),
            (__bridge NSString *)kIOSurfacePixelFormat: @((uint32_t)0x6c313072u),
        };
        IOSurfaceRef pq10 = IOSurfaceCreate((__bridge CFDictionaryRef)pqProps);
        if (!pq10) {
            CFRelease(rgha);
            return -7;
        }
        if (gh_screen_detect_surface_format(pq10) != GH_FMT_PQ10) {
            CFRelease(pq10);
            CFRelease(rgha);
            return -8;
        }
        [GHMetalPresenter applyColorFormat:GH_FMT_PQ10 toMetalLayer:p.metalLayer];
        BOOL pqOk = (p.metalLayer.pixelFormat == MTLPixelFormatRGBA16Float &&
                     p.metalLayer.wantsExtendedDynamicRangeContent &&
                     [p.metalLayer.preferredDynamicRange isEqualToString:CADynamicRangeHigh] &&
                     CFEqual(CGColorSpaceGetName(p.metalLayer.colorspace), kCGColorSpaceITUR_2100_PQ) &&
                     p.metalLayer.EDRMetadata != nil);

        [GHMetalPresenter applyColorFormat:GH_FMT_RGHA16F toMetalLayer:p.metalLayer];
        BOOL rghaCleared = (p.metalLayer.pixelFormat == MTLPixelFormatRGBA16Float &&
                            p.metalLayer.wantsExtendedDynamicRangeContent &&
                            [p.metalLayer.preferredDynamicRange isEqualToString:CADynamicRangeHigh] &&
                            CFEqual(CGColorSpaceGetName(p.metalLayer.colorspace), kCGColorSpaceExtendedLinearSRGB) &&
                            p.metalLayer.EDRMetadata == nil);

        [GHMetalPresenter applyColorFormat:GH_FMT_BGRA8 toMetalLayer:p.metalLayer];
        BOOL restored = (p.metalLayer.pixelFormat == MTLPixelFormatBGRA8Unorm &&
                         !p.metalLayer.wantsExtendedDynamicRangeContent &&
                         [p.metalLayer.preferredDynamicRange isEqualToString:CADynamicRangeStandard] &&
                         p.metalLayer.EDRMetadata == nil);
        // Verify Metal-pass cursor glyph upload & toggle.
        uint8_t glyph[16 * 16 * 4];
        memset(glyph, 0x80, sizeof(glyph));
        [p updateCursorGlyphWidth:16 height:16 hotX:2 hotY:3 bgra:glyph bytes:sizeof(glyph)];
        [p updateCursorPositionX:100 y:80 shown:YES];
        [p setMetalCursorEnabled:YES];
        BOOL cursorOk = p.metalCursorEnabled;
        [p setMetalCursorEnabled:NO];
        cursorOk = cursorOk && !p.metalCursorEnabled;
        CFRelease(pq10);
        CFRelease(rgha);
        return (ok && pqOk && rghaCleared && restored && cursorOk) ? 0 : -6;
    }
}
