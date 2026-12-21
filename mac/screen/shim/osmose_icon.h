/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0 */
#import <AppKit/AppKit.h>

// Guest bytes reach Apple's PNG decoder in this process. Pass on only the header
// and the pixel data of a plain 64x64 picture with 8 bits a channel. A colour
// profile, palette, text, animation or interlacing never gets that far.
static NSData *plainIcon(NSData *png) {
    static const unsigned char magic[] = {137,80,78,71,13,10,26,10};
    static const unsigned char head[] = {'I','H','D','R', 0,0,0,64, 0,0,0,64, 8};
    const unsigned char *p = png.bytes;
    NSUInteger n = png.length, at = sizeof magic;
    if (n < at || n > 128 * 1024 || memcmp(p, magic, at)) return nil;
    NSMutableData *plain = [NSMutableData dataWithBytes:magic length:sizeof magic];
    BOOL header = NO, pixels = NO;
    while (n - at >= 12) {
        NSUInteger len = (NSUInteger)p[at] << 24 | (NSUInteger)p[at+1] << 16 | (NSUInteger)p[at+2] << 8 | p[at+3];
        const unsigned char *type = p + at + 4;
        if (len > n - at - 12) return nil;
        NSUInteger whole = len + 12;
        if (!header) {
            // Then RGB or RGBA, deflate, the standard filter and no interlacing.
            if (len != 13 || memcmp(type, head, sizeof head) || (type[13] != 2 && type[13] != 6) ||
                type[14] || type[15] || type[16]) return nil;
            header = YES;
            [plain appendBytes:p + at length:whole];
        } else if (!memcmp(type, "IDAT", 4)) {
            pixels = YES;
            [plain appendBytes:p + at length:whole];
        } else if (!memcmp(type, "IEND", 4)) {
            if (len || !pixels) return nil;
            [plain appendBytes:p + at length:whole];
            return plain;
        }
        at += whole;
    }
    return nil;
}

// The helper returns one 64x64 PNG for a window. Keep the icon independent of
// any file representation or alternate image types an NSImage could contain.
static NSImage *windowIcon(NSData *png) {
    png = png ? plainIcon(png) : nil;
    if (!png) return nil;
    CGDataProviderRef provider = CGDataProviderCreateWithCFData((__bridge CFDataRef)png);
    if (!provider) return nil;
    CGImageRef image = CGImageCreateWithPNGDataProvider(provider, NULL, false, kCGRenderingIntentDefault);
    CGDataProviderRelease(provider);
    if (!image) return nil;
    if (CGImageGetWidth(image) != 64 || CGImageGetHeight(image) != 64) {
        CGImageRelease(image);
        return nil;
    }
    NSImage *icon = [[NSImage alloc] initWithCGImage:image size:NSMakeSize(64,64)];
    CGImageRelease(image);
    return icon;
}

// Both executables carry the same trusted image, including a viewer launched as a
// standalone helper where NSApp.applicationIconImage can be the generic app icon.
static NSImage *guesthouseBadge(void) {
    static const unsigned char bytes[] = {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wc23-extensions"
#embed "../../Resources/Assets.xcassets/AppIcon.appiconset/icon_32x32@2x.png"
#pragma clang diagnostic pop
    };
    return [[NSImage alloc] initWithData:[NSData dataWithBytes:bytes length:sizeof bytes]];
}

static NSImage *markedIcon(NSImage *icon, NSImage *own) {
    return [NSImage imageWithSize:NSMakeSize(128,128) flipped:NO drawingHandler:^BOOL(NSRect rect) {
        if (icon) {
            [icon drawInRect:rect];
        } else {
            // The Windows helper only has a picture once the program opens.
            [[NSColor colorWithSRGBRed:0.14 green:0.36 blue:0.73 alpha:1] setFill];
            [[NSBezierPath bezierPathWithRoundedRect:NSInsetRect(rect, 5, 5) xRadius:22 yRadius:22] fill];
            [NSColor.whiteColor setFill];
            NSRectFill(NSMakeRect(26,45,76,58));
            [NSColor.systemBlueColor setFill];
            NSRectFill(NSMakeRect(31,50,66,40));
        }
        [own drawInRect:NSMakeRect(NSMaxX(rect) - 56, 0, 56, 56)];
        return YES;
    }];
}
