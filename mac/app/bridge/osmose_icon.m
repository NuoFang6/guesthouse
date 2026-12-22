/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#import "../../screen/shim/osmose_icon.h"
#import <CoreServices/CoreServices.h>

// Registration helps Launch Services discover the nested application without
// opening it. Spotlight performs its own indexing asynchronously.
bool gh_osmose_register(const char *path) {
    @autoreleasepool {
        NSURL *url = [NSURL fileURLWithFileSystemRepresentation:path isDirectory:YES relativeToURL:nil];
        return LSRegisterURL((__bridge CFURLRef)url, true) == noErr;
    }
}

// Re-encode decoded pixels. Finder must never receive the guest's original chunks.
size_t gh_osmose_png(const void *source, size_t length, void *out, size_t capacity) {
    @autoreleasepool {
        NSImage *image = length ? windowIcon([NSData dataWithBytes:source length:length]) : nil;
        if (length && !image) return 0;
        NSImage *own = guesthouseBadge();
        if (!own) return 0;
        NSBitmapImageRep *bitmap = [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL
            pixelsWide:64 pixelsHigh:64 bitsPerSample:8 samplesPerPixel:4 hasAlpha:YES
            isPlanar:NO colorSpaceName:NSDeviceRGBColorSpace bytesPerRow:0 bitsPerPixel:0];
        NSGraphicsContext *context = [NSGraphicsContext graphicsContextWithBitmapImageRep:bitmap];
        if (!context) return 0;
        [NSGraphicsContext saveGraphicsState];
        NSGraphicsContext.currentContext = context;
        [markedIcon(image, own) drawInRect:NSMakeRect(0,0,64,64)];
        [NSGraphicsContext restoreGraphicsState];
        NSData *png = plainIcon([bitmap representationUsingType:NSBitmapImageFileTypePNG properties:@{}]);
        if (!png.length || png.length > capacity) return 0;
        memcpy(out, png.bytes, png.length);
        return png.length;
    }
}
