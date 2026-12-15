/* SPDX-License-Identifier: GPL-2.0-or-later */
#import "screen_objc.h"

// File URLs take precedence over Finder's text or image previews.
static NSData *readItem(NSPasteboard *board, bool rich, bool images, int *kind) {
    if ([board.types containsObject:NSPasteboardTypeFileURL]) {
        *kind = 3;
        return nil;
    }
    NSString *text = [board stringForType:NSPasteboardTypeString];
    NSData *plain = [text dataUsingEncoding:NSUTF8StringEncoding];
    if (plain.length && plain.length <= (1 << 20) && !memchr(plain.bytes, 0, plain.length)) {
        NSData *rtf = rich ? [board dataForType:NSPasteboardTypeRTF] : nil;
        if (rtf.length >= 5 && rtf.length <= (4 << 20) && !memcmp(rtf.bytes, "{\\rtf", 5)) {
            NSMutableData *both = [plain mutableCopy];
            [both appendBytes:"" length:1];
            [both appendData:rtf];
            *kind = 2;
            return both;
        }
        *kind = 0;
        return plain;
    }
    if (!images) return nil;
    *kind = 1;
    NSData *png = [board dataForType:NSPasteboardTypePNG];
    if (!png) {
        NSData *tiff = [board dataForType:NSPasteboardTypeTIFF];
        if (!tiff || tiff.length > (128 << 20)) return nil;
        NSBitmapImageRep *rep = [NSBitmapImageRep imageRepWithData:tiff];
        if (!rep || rep.pixelsWide <= 0 || rep.pixelsHigh <= 0 ||
            rep.pixelsWide > 32000000 / rep.pixelsHigh) return nil;
        png = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
    }
    return png.length <= (64 << 20) ? png : nil;
}

uint8_t *gh_screen_read_item(bool rich, bool images, int *kind, size_t *len) {
    @autoreleasepool {
        NSData *data = readItem(GHSessionBoard(), rich, images, kind);
        if (!data.length) return NULL;
        uint8_t *bytes = malloc(data.length);
        if (bytes) {
            *len = data.length;
            memcpy(bytes, data.bytes, data.length);
        }
        return bytes;
    }
}

static BOOL putItem(NSPasteboard *board, int kind, NSData *data) {
    NSPasteboardItem *item = [NSPasteboardItem new];
    if (kind == 1) {
        if (data.length < 24 || data.length > (64 << 20) || memcmp(data.bytes, "\211PNG\r\n\032\n", 8)) return NO;
        uint32_t dims[2];
        memcpy(dims, (const uint8_t *)data.bytes + 16, 8);
        uint64_t pixels = (uint64_t)CFSwapInt32BigToHost(dims[0]) * CFSwapInt32BigToHost(dims[1]);
        if (!pixels || pixels > 32000000) return NO;
        NSBitmapImageRep *rep = [NSBitmapImageRep imageRepWithData:data];
        if (!rep) return NO;
        [item setData:data forType:NSPasteboardTypePNG];
        NSData *tiff = rep.TIFFRepresentation;
        if (tiff) [item setData:tiff forType:NSPasteboardTypeTIFF];
    } else if (kind == 2) {
        const uint8_t *start = data.bytes;
        const uint8_t *zero = memchr(start, 0, data.length);
        if (!zero || zero == start || zero - start > (1 << 20)) return NO;
        size_t size = data.length - (zero - start) - 1;
        if (size < 5 || size > (4 << 20) || memcmp(zero + 1, "{\\rtf", 5)) return NO;
        NSString *text = [[NSString alloc] initWithBytes:start length:zero-start encoding:NSUTF8StringEncoding];
        if (!text) return NO;
        [item setString:text forType:NSPasteboardTypeString];
        [item setData:[NSData dataWithBytes:zero+1 length:size] forType:NSPasteboardTypeRTF];
    } else return NO;
    [board clearContents];
    return [board writeObjects:@[item]];
}

bool gh_screen_put_item(int kind, const uint8_t *bytes, size_t len) {
    @autoreleasepool {
        bool accepted = putItem(GHSessionBoard(), kind, [NSData dataWithBytes:bytes length:len]);
#ifdef GH_TEST_FULL_DRAG
        if (accepted && kind == 1) {
            NSString *root = NSProcessInfo.processInfo.environment[@"GH_TEST_DRAG_DIR"];
            NSData *png = [GHSessionBoard() dataForType:NSPasteboardTypePNG];
            if ([png writeToFile:[root stringByAppendingPathComponent:@"Explorer.png"] atomically:YES])
                fprintf(stderr, "PASS screenshot on private pasteboard, %lu bytes\n", (unsigned long)png.length);
        }
#endif
        return accepted;
    }
}

int gh_screen_test_pasteboard(void) {
    @autoreleasepool {
        NSPasteboard *p = [NSPasteboard pasteboardWithUniqueName];
        @try {
            int kind = -1;
            const char rich[] = "Mac\0{\\rtf1\\ansi\\b Mac}";
            NSData *sample = [NSData dataWithBytes:rich length:sizeof(rich)-1];
            if (!putItem(p, 2, sample) || ![readItem(p, true, true, &kind) isEqual:sample] || kind != 2) return 1;
            if (putItem(p, 1, sample)) return 2;
            NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL
                pixelsWide:13 pixelsHigh:9 bitsPerSample:8 samplesPerPixel:3 hasAlpha:NO isPlanar:NO
                colorSpaceName:NSDeviceRGBColorSpace bytesPerRow:0 bitsPerPixel:0];
            memset(rep.bitmapData, 91, rep.bytesPerRow * 9);
            [p clearContents];
            [p setData:rep.TIFFRepresentation forType:NSPasteboardTypeTIFF];
            NSData *png = readItem(p, false, true, &kind);
            if (!png || kind != 1 || !putItem(p, 1, png)) return 3;
            if (![readItem(p, false, true, &kind) isEqual:png] || ![p dataForType:NSPasteboardTypeTIFF]) return 4;
            [p clearContents];
            [p writeObjects:@[[NSURL fileURLWithPath:@"/tmp/test"]]];
            if (readItem(p, true, true, &kind) || kind != 3) return 5;
            return 0;
        } @finally { [p releaseGlobally]; }
    }
}
