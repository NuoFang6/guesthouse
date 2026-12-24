/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#import "screen_objc.h"

#import <Security/Security.h>
#import <dlfcn.h>

static char *dup_nsstring(NSString *s) {
    if (!s) return NULL;
    const char *utf8 = s.UTF8String;
    return utf8 ? strdup(utf8) : NULL;
}

static NSCursor *build_guest_cursor(uint32_t w, uint32_t h, uint32_t hx, uint32_t hy, double scale, const uint8_t *bgra, size_t len) {
    size_t need = (size_t)w * (size_t)h * 4;
    if (w == 0 || h == 0 || scale <= 0.0 || !bgra || len < need) return nil;
    CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
    CGBitmapInfo info = (CGBitmapInfo)kCGBitmapByteOrder32Little | (CGBitmapInfo)kCGImageAlphaPremultipliedFirst;
    CGContextRef ctx = CGBitmapContextCreate(NULL, w, h, 8, w * 4, cs, info);
    if (cs) CGColorSpaceRelease(cs);
    if (!ctx) return nil;
    void *dst = CGBitmapContextGetData(ctx);
    if (!dst) { CGContextRelease(ctx); return nil; }
    memcpy(dst, bgra, need);
    CGImageRef cgImg = CGBitmapContextCreateImage(ctx);
    CGContextRelease(ctx);
    if (!cgImg) return nil;
    NSSize sz = NSMakeSize(MAX(1.0, (double)w * scale), MAX(1.0, (double)h * scale));
    NSImage *img = [[NSImage alloc] initWithCGImage:cgImg size:sz];
    CGImageRelease(cgImg);
    CGFloat rx = MIN(MAX(0.0, (double)hx * scale), sz.width - 1.0);
    CGFloat ry = MIN(MAX(0.0, (double)hy * scale), sz.height - 1.0);
    return [[NSCursor alloc] initWithImage:img hotSpot:NSMakePoint(rx, ry)];
}

void gh_screen_app_run(double quit_after_secs, void (*on_ready)(void *), void *ctx) {
    @autoreleasepool {
        NSApplication *app = [NSApplication sharedApplication];
        GHAppDelegate *del = [[GHAppDelegate alloc] init];
        del.quitAfterSecs = quit_after_secs;
        del.onReady = on_ready;
        del.readyCtx = ctx;
        app.delegate = del;
        [app run];
    }
}

void gh_screen_app_terminate(void) {
    dispatch_async(dispatch_get_main_queue(), ^{ [NSApp terminate:nil]; });
}

static NSUserDefaults *defaults_for(const char *suite_or_null);

GHScreenUI *gh_screen_ui_create(const char *title, const char *subtitle, const char *defaults_suite, GHScreenCallbacks cb, bool hidden) {
    NSString *titleStr = title ? [NSString stringWithUTF8String:title] : @"Screen";
    const char *smallEnv = getenv("GUESTHOUSE_SCREEN_SMALL");
    BOOL smallWin = (smallEnv && strcmp(smallEnv, "1") == 0);
    CGFloat initW = smallWin ? 400.0 : 1280.0;
    CGFloat initH = smallWin ? 225.0 : 760.0;
    GHScreenView *view = [[GHScreenView alloc] initWithTitle:titleStr callbacks:cb];
    view.frame = NSMakeRect(0, 0, initW, initH);
    NSWindowStyleMask style = NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable | NSWindowStyleMaskResizable | NSWindowStyleMaskFullSizeContentView;
    NSWindow *win = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, initW, initH)
                                                styleMask:style
                                                  backing:NSBackingStoreBuffered
                                                    defer:NO];
    view.pillView.preferences = defaults_for(defaults_suite);
    win.contentView = view;
    win.contentMinSize = NSMakeSize(320, 180);
    win.title = titleStr;
    win.subtitle = subtitle ? [NSString stringWithUTF8String:subtitle] : @"";
    win.titlebarAppearsTransparent = YES;
    win.titlebarSeparatorStyle = NSTitlebarSeparatorStyleNone;
    win.acceptsMouseMovedEvents = YES;
    win.titleVisibility = NSWindowTitleHidden;
    win.movableByWindowBackground = NO;
    win.opaque = YES;
    win.backgroundColor = NSColor.blackColor;
    win.appearance = [NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];
    win.releasedWhenClosed = NO;

    [win standardWindowButton:NSWindowCloseButton].hidden = YES;
    [win standardWindowButton:NSWindowMiniaturizeButton].hidden = YES;
    [win standardWindowButton:NSWindowZoomButton].hidden = YES;

    const char *originEnv = getenv("GUESTHOUSE_SCREEN_ORIGIN");
    int ox = 0, oy = 0;
    if (originEnv && sscanf(originEnv, "%d,%d", &ox, &oy) == 2 && NSScreen.screens.firstObject) {
        CGFloat topY = NSMaxY(NSScreen.screens.firstObject.frame);
        [win setFrameTopLeftPoint:NSMakePoint((CGFloat)ox, topY - (CGFloat)oy)];
    } else {
        [win center];
    }
    const char *noActEnv = getenv("GUESTHOUSE_SCREEN_NO_ACTIVATE");
    BOOL noActivate = (noActEnv && strcmp(noActEnv, "1") == 0);
    if (!hidden) {
        if (noActivate) {
            win.ignoresMouseEvents = YES;
            [win orderFrontRegardless];
        } else {
            [win makeKeyAndOrderFront:nil];
        }
    }
    [view refreshDirectDisplaySnapshot];

    GHAppDelegate *del = (GHAppDelegate *)NSApp.delegate;
    if ([del respondsToSelector:@selector(setOnWillTerminate:)]) {
        del.onWillTerminate = cb.on_will_terminate;
        del.termCtx = cb.ctx;
    }

    struct GHScreenUI *ui = calloc(1, sizeof(struct GHScreenUI));
    ui->view = view;
    ui->window = win;
    ui->presenter = view.presenter;
    GHAppsSetCursorHost(view);
#ifdef GH_TEST_FULL_DRAG
    GHTestAttach(ui);
#endif
    return ui;
}

void gh_screen_ui_destroy(GHScreenUI *ui) {
    if (!ui) return;
    GHScreenView *v = ui->view;
    NSWindow *w = ui->window;
    void (^cleanup)(void) = ^{
        [v.fastInput stop];
        [v.pillView invalidateTimers];
        if (v.motionMonitor) { [NSEvent removeMonitor:v.motionMonitor]; v.motionMonitor = nil; }
        [v.displayLink invalidate];
        v.displayLink = nil;
        [w close];
    };
    if ([NSThread isMainThread]) {
        cleanup();
    } else {
        dispatch_sync(dispatch_get_main_queue(), cleanup);
    }
    ui->view = nil;
    ui->window = nil;
    ui->presenter = nil;
    GHAppsSetCursorHost(nil);
    free(ui);
}

void gh_screen_ui_set_title_subtitle(GHScreenUI *ui, const char *title, const char *subtitle) {
    if (!ui) return;
    NSString *t = title ? [NSString stringWithUTF8String:title] : @"";
    NSString *s = subtitle ? [NSString stringWithUTF8String:subtitle] : @"";
    NSWindow *w = ui->window;
    GHScreenView *v = ui->view;
    dispatch_async(dispatch_get_main_queue(), ^{
        w.title = t;
        w.subtitle = s;
        [v.pillView setMachineTitle:t];
    });
}

void gh_screen_ui_set_empty(GHScreenUI *ui, bool show_empty, const char *msg, int action_kind, bool action_enabled) {
    if (!ui) return;
    NSString *text = msg ? [NSString stringWithUTF8String:msg] : @"";
    GHScreenView *v = ui->view;
    dispatch_async(dispatch_get_main_queue(), ^{
        v.emptyOverlay.hidden = !show_empty;
        v.emptyLabel.stringValue = text;
        v.emptyActionKind = action_kind;
        v.emptyActionBtn.hidden = (action_kind == 0);
        v.emptyOverlay.layer.backgroundColor = action_kind == 3 ? [NSColor colorWithWhite:0 alpha:0.83].CGColor : NULL;
        v.emptyActionBtn.title = action_kind == 3 ? @"Continue" : (action_kind == 2 ? @"Report a Problem…" : @"Start");
        v.emptyActionBtn.enabled = action_enabled;
        [v refreshDirectDisplaySnapshot];
    });
}

void gh_screen_ui_set_capture_badge(GHScreenUI *ui, bool captured, bool pointer_taken, const char *system_name) {
    if (!ui) return;
    NSString *sys = system_name ? [NSString stringWithUTF8String:system_name] : @"machine";
    GHScreenView *v = ui->view;
    dispatch_async(dispatch_get_main_queue(), ^{
        v.captured = captured;
        v.pointerTaken = pointer_taken;
        [v.pillView setCaptureCaptured:captured pointerTaken:pointer_taken systemName:sys];
        [v.fastInput updateFocusState];
    });
}

void gh_screen_ui_set_pointer_note(GHScreenUI *ui, const char *note_or_null) {
    if (!ui) return;
    NSString *note = note_or_null ? [NSString stringWithUTF8String:note_or_null] : nil;
    GHScreenView *v = ui->view;
    dispatch_async(dispatch_get_main_queue(), ^{
        if (note && note.length > 0) {
            v.noteLabel.stringValue = note;
            v.notePill.hidden = NO;
        } else {
            v.notePill.hidden = YES;
        }
        [v refreshDirectDisplaySnapshot];
        GHAppsSetNote(GHAppsActive() ? note : nil);
    });
}

void gh_screen_ui_set_viewer_pill(GHScreenUI *ui, const char *text_or_null) {
    if (!ui) return;
    NSString *txt = text_or_null ? [NSString stringWithUTF8String:text_or_null] : nil;
    GHScreenView *v = ui->view;
    dispatch_async(dispatch_get_main_queue(), ^{
        if (txt && txt.length > 0) {
            v.viewerLabel.stringValue = txt;
            v.viewerPill.hidden = NO;
        } else {
            v.viewerPill.hidden = YES;
        }
        [v refreshDirectDisplaySnapshot];
    });
}

void gh_screen_ui_set_stats(GHScreenUI *ui, bool visible, const char *text_or_empty) {
    if (!ui) return;
    NSString *txt = text_or_empty ? [NSString stringWithUTF8String:text_or_empty] : @"";
    GHScreenView *v = ui->view;
    dispatch_async(dispatch_get_main_queue(), ^{
        v.statsPill.hidden = !visible;
        v.statsLabel.stringValue = txt;
        [v refreshDirectDisplaySnapshot];
    });
}

void gh_screen_ui_set_toolbar_state(GHScreenUI *ui, bool has_input, bool pointer_taken, bool running, bool stats_on, bool sound) {
    if (!ui) return;
    GHScreenView *v = ui->view;
    dispatch_async(dispatch_get_main_queue(), ^{
        [v.pillView setHasInput:has_input pointerTaken:pointer_taken running:running statsOn:stats_on sound:sound];
    });
}

void gh_screen_ui_set_send_keys(GHScreenUI *ui, const char *titles_tsv) {
    if (!ui || !titles_tsv) return;
    NSArray<NSString *> *raw = [[NSString stringWithUTF8String:titles_tsv] componentsSeparatedByString:@"\n"];
    NSMutableArray<NSString *> *items = [[NSMutableArray alloc] init];
    for (NSString *t in raw) if (t.length > 0) [items addObject:t];
    GHScreenView *v = ui->view;
    dispatch_async(dispatch_get_main_queue(), ^{
        [v.pillView updateSendKeyTitles:items];
    });
}

void gh_screen_ui_wake_display_link(GHScreenUI *ui) {
    if (!ui) return;
    GHScreenView *v = ui->view;
    dispatch_async(dispatch_get_main_queue(), ^{ v.displayLink.paused = NO; });
}

void gh_screen_ui_query_view_metrics(GHScreenUI *ui, double *width, double *height, int *refresh_hz, double *scale) {
    if (!ui) return;
    NSSize b = ui->view.bounds.size;
    NSScreen *s = ui->window.screen ?: NSScreen.mainScreen;
    if (width) *width = b.width;
    if (height) *height = b.height;
    if (refresh_hz) *refresh_hz = s ? (int)s.maximumFramesPerSecond : 60;
    if (scale) *scale = ui->window ? ui->window.backingScaleFactor : 2.0;
}

void GHToggleFullscreen(NSWindow *w, NSString *mon) {
    if ((w.styleMask & NSWindowStyleMaskFullScreen) == 0 && mon.length > 0) {
        for (NSScreen *scr in NSScreen.screens) {
            if ([scr.localizedName isEqualToString:mon] && scr != w.screen) {
                NSRect vis = scr.visibleFrame;
                NSRect f = w.frame;
                CGFloat x = MAX(vis.origin.x, MIN(NSMidX(vis) - f.size.width / 2.0, NSMaxX(vis) - f.size.width));
                CGFloat y = MAX(vis.origin.y, MIN(NSMidY(vis) - f.size.height / 2.0, NSMaxY(vis) - f.size.height));
                [w setFrameOrigin:NSMakePoint(x, y)];
                break;
            }
        }
    }
    [w toggleFullScreen:nil];
}

void gh_screen_ui_enter_fullscreen(GHScreenUI *ui, const char *monitor_name) {
    if (!ui) return;
    NSString *mon = monitor_name ? [NSString stringWithUTF8String:monitor_name] : @"";
    NSWindow *w = ui->window;
    dispatch_async(dispatch_get_main_queue(), ^{
        GHToggleFullscreen(w, mon);
    });
}

void gh_screen_ui_alert(GHScreenUI *ui, const char *title, const char *message) {
    if (!ui) return;
    NSString *t = title ? [NSString stringWithUTF8String:title] : @"";
    NSString *m = message ? [NSString stringWithUTF8String:message] : @"";
    NSWindow *w = ui->window;
    dispatch_async(dispatch_get_main_queue(), ^{
        NSAlert *a = [[NSAlert alloc] init];
        a.messageText = t;
        a.informativeText = m;
        [a addButtonWithTitle:@"OK"];
        [a beginSheetModalForWindow:w completionHandler:nil];
    });
}

void gh_screen_ui_make_first_responder(GHScreenUI *ui, bool capture) {
    if (!ui) return;
    GHScreenView *v = ui->view;
    NSWindow *w = ui->window;
    dispatch_async(dispatch_get_main_queue(), ^{
        v.captured = capture;
        if (capture) [w makeFirstResponder:v];
        else if (w.firstResponder == v) [w makeFirstResponder:nil];
        [v.fastInput updateFocusState];
    });
}

void gh_screen_ui_capture_pointer(GHScreenUI *ui, bool take) {
    if (!ui) return;
    GHScreenView *v = ui->view;
    NSWindow *w = ui->window;
    dispatch_async(dispatch_get_main_queue(), ^{
        if (take && !v.motionMonitor) {
            NSRect b = v.bounds;
            NSPoint mid = [v convertPoint:NSMakePoint(NSMidX(b), NSMidY(b)) toView:nil];
            NSPoint scrPt = [w convertPointToScreen:mid];
            NSScreen *first = NSScreen.screens.firstObject;
            if (first) CGWarpMouseCursorPosition(CGPointMake(scrPt.x, NSMaxY(first.frame) - scrPt.y));
            CGAssociateMouseAndMouseCursorPosition(false);
            [NSCursor hide];
            __weak GHScreenView *weakV = v;
            NSEventMask mask = NSEventMaskMouseMoved | NSEventMaskLeftMouseDragged | NSEventMaskRightMouseDragged | NSEventMaskOtherMouseDragged;
            v.motionMonitor = [NSEvent addLocalMonitorForEventsMatchingMask:mask handler:^NSEvent *(NSEvent *ev) {
                GHScreenView *sv = weakV;
                if (sv && sv.pointerTaken) {
                    if (![sv.fastInput isRawMouseSpeaking] && sv.cb.on_mouse_motion) {
                        sv.cb.on_mouse_motion(sv.cb.ctx, ev.deltaX, ev.deltaY);
                    }
                    return nil;
                }
                return ev;
            }];
            v.pointerTaken = YES;
            [v.fastInput setPointerTaken:YES];
        } else if (!take && v.pointerTaken) {
            v.pointerTaken = NO;
            [v.fastInput setPointerTaken:NO];
            if (v.motionMonitor) { [NSEvent removeMonitor:v.motionMonitor]; v.motionMonitor = nil; }
            CGAssociateMouseAndMouseCursorPosition(true);
            [NSCursor unhide];
        }
    });
}

void gh_screen_ui_set_cursor(
    GHScreenUI *ui, int appearance, uint32_t w, uint32_t h, uint32_t hx, uint32_t hy,
    double scale, const uint8_t *bgra, size_t len)
{
    if (!ui) return;
    NSData *data = (appearance == GH_CURSOR_GUEST_HARDWARE && bgra && len > 0) ? [NSData dataWithBytes:bgra length:len] : nil;
    GHScreenView *v = ui->view;
    dispatch_async(dispatch_get_main_queue(), ^{
        v.cursorAppearance = appearance;
        NSPoint point = [v convertPoint:v.window.mouseLocationOutsideOfEventStream fromView:nil];
        BOOL overPill = (!GHAppsActive() || v.window.visible) && [v.pillView containsWindowPoint:point];
        if (overPill) {
            [NSCursor.arrowCursor set];
        } else if (appearance == GH_CURSOR_HIDDEN) {
            [v.hiddenCursor set];
        } else if (appearance == GH_CURSOR_GUEST_HARDWARE && data) {
            if (!v.cachedGuestCursor || v.cursorKeyW != w || v.cursorKeyH != h ||
                v.cursorKeyHx != hx || v.cursorKeyHy != hy ||
                fabs(v.cursorKeyScale - scale) > 0.001 || ![v.cursorKeyData isEqualToData:data])
            {
                v.cachedGuestCursor = build_guest_cursor(w, h, hx, hy, scale, data.bytes, data.length);
                v.cursorKeyW = w; v.cursorKeyH = h; v.cursorKeyHx = hx; v.cursorKeyHy = hy;
                v.cursorKeyScale = scale; v.cursorKeyData = data;
            }
            [(v.cachedGuestCursor ?: [NSCursor arrowCursor]) set];
        } else {
            [[NSCursor arrowCursor] set];
        }
    });
}

void gh_screen_ui_direct_display_state(GHScreenUI *ui, uint32_t pic_w, uint32_t pic_h, GHDirectDisplayState *out) {
    if (!out) return;
    memset(out, 0, sizeof(*out));
    if (!ui || !ui->view) return;
    [ui->view readDirectDisplayStateForPictureWidth:pic_w height:pic_h outState:out];
}

void gh_screen_presenter_set_metal_cursor(GHScreenUI *ui, bool enabled) {
    if (ui && ui->presenter) [ui->presenter setMetalCursorEnabled:enabled];
}

void gh_screen_presenter_set_cursor_glyph(
    GHScreenUI *ui, uint32_t width, uint32_t height, uint32_t hot_x, uint32_t hot_y,
    const uint8_t *bgra, size_t len)
{
    if (ui && ui->presenter) {
        [ui->presenter updateCursorGlyphWidth:width height:height hotX:hot_x hotY:hot_y bgra:bgra bytes:len];
    }
}

void gh_screen_presenter_set_cursor_state(GHScreenUI *ui, int32_t x, int32_t y, bool shown) {
    if (ui && ui->presenter) {
        [ui->presenter updateCursorPositionX:x y:y shown:shown];
    }
}

bool gh_screen_presenter_set_shared_event(GHScreenUI *ui, void *retained_shared_event) {
    if (!retained_shared_event) {
        if (ui) ui->presenter.sharedEvent = nil;
        return false;
    }
    id handleObj = (__bridge_transfer id)retained_shared_event;
    if (!ui || !ui->presenter || !ui->presenter.metalLayer.device) return false;
    typedef id (*MakeSharedEventSel)(id, SEL, id);
    id<MTLDevice> dev = ui->presenter.metalLayer.device;
    SEL sel = NSSelectorFromString(@"newSharedEventWithHandle:");
    if ([dev respondsToSelector:sel]) {
        MakeSharedEventSel fn = (MakeSharedEventSel)[(NSObject *)dev methodForSelector:sel];
        id<MTLSharedEvent> ev = fn(dev, sel, handleObj);
        if (ev) {
            ui->presenter.sharedEvent = ev;
            return true;
        }
    }
    return false;
}

GHPixelFormat gh_screen_presenter_update_slots(
    GHScreenUI *ui, uint32_t gen, uint32_t w, uint32_t h, uint32_t cnt, IOSurfaceRef const *surfaces)
{
    if (!ui || !ui->presenter) return GH_FMT_BGRA8;
    return [ui->presenter updateSlotsGeneration:gen width:w height:h count:cnt surfaces:surfaces];
}

void gh_screen_presenter_clear_slots(GHScreenUI *ui) {
    if (ui && ui->presenter) [ui->presenter clearSlots];
}

void gh_screen_presenter_clear(GHScreenUI *ui) {
    if (ui && ui->presenter) [ui->presenter clear];
}

bool gh_screen_presenter_present_layer(GHScreenUI *ui, IOSurfaceRef surface, GHPixelFormat fmt) {
    if (!ui || !ui->presenter) return false;
    return [ui->presenter presentLayerSurface:surface format:fmt];
}

bool gh_screen_presenter_present_metal(
    GHScreenUI *ui, uint32_t gen, uint32_t slot, uint64_t wait_value,
    bool *missing_event, uint64_t host_time,
    void (*on_completed)(void *, uint32_t, uint32_t),
    const GHScreenPresented *on_presented,
    void *cb_ctx)
{
    if (!ui || !ui->presenter) return false;
    return [ui->presenter presentMetalSlot:slot generation:gen waitValue:wait_value
                                    missingEvent:missing_event hostTime:host_time
                               onCompleted:on_completed onPresented:on_presented cbCtx:cb_ctx];
}

bool gh_screen_is_signed_build(void) {
    static BOOL cached = NO;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        SecCodeRef code = NULL;
        if (SecCodeCopySelf(kSecCSDefaultFlags, &code) == errSecSuccess && code) {
            SecStaticCodeRef sc = NULL;
            if (SecCodeCopyStaticCode(code, kSecCSDefaultFlags, &sc) == errSecSuccess && sc) {
                CFDictionaryRef info = NULL;
                if (SecCodeCopySigningInformation(sc, kSecCSSigningInformation, &info) == errSecSuccess && info) {
                    NSDictionary *dict = (__bridge NSDictionary *)info;
                    NSString *team = dict[(__bridge NSString *)kSecCodeInfoTeamIdentifier];
                    cached = ([team isKindOfClass:[NSString class]] && team.length > 0);
                    CFRelease(info);
                }
                CFRelease(sc);
            }
            CFRelease(code);
        }
    });
    return cached;
}

bool gh_screen_activate_pid(int32_t pid, const char *bundle_id) {
    NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
    if (!app) return false;
    if (bundle_id && bundle_id[0] != '\0') {
        NSString *want = [NSString stringWithUTF8String:bundle_id];
        if (![app.bundleIdentifier isEqualToString:want]) return false;
    }
    return [app activateWithOptions:0];
}

bool gh_screen_open_main_app(const char *app_bundle_path) {
    NSArray<NSRunningApplication *> *running = [NSRunningApplication runningApplicationsWithBundleIdentifier:@"com.ruxn.guesthouse"];
    if (running.firstObject) {
        [running.firstObject activateWithOptions:0];
        return true;
    }
    if (app_bundle_path) {
        NSURL *url = [NSURL fileURLWithPath:[NSString stringWithUTF8String:app_bundle_path]];
        if ([url.pathExtension isEqualToString:@"app"]) {
            [NSWorkspace.sharedWorkspace openApplicationAtURL:url configuration:[NSWorkspaceOpenConfiguration configuration] completionHandler:nil];
            return true;
        }
    }
    return false;
}

void gh_screen_dispatch_main_async(void (*fn)(void *), void *ctx) {
    dispatch_async(dispatch_get_main_queue(), ^{ if (fn) fn(ctx); });
}

void gh_screen_dispatch_after_secs(double secs, void (*fn)(void *), void *ctx) {
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(secs * NSEC_PER_SEC)), dispatch_get_main_queue(), ^{
        if (fn) fn(ctx);
    });
}

static NSUserDefaults *defaults_for(const char *suite_or_null) {
    if (suite_or_null && suite_or_null[0] != '\0') {
        NSUserDefaults *d = [[NSUserDefaults alloc] initWithSuiteName:[NSString stringWithUTF8String:suite_or_null]];
        if (d) return d;
    }
    return NSUserDefaults.standardUserDefaults;
}

bool gh_screen_prefs_bool(const char *suite_or_null, const char *key, bool fallback) {
    NSUserDefaults *d = defaults_for(suite_or_null);
    id obj = [d objectForKey:[NSString stringWithUTF8String:key]];
    return obj ? [d boolForKey:[NSString stringWithUTF8String:key]] : fallback;
}

void gh_screen_prefs_set_bool(const char *suite_or_null, const char *key, bool value) {
    if (!key) return;
    NSUserDefaults *d = defaults_for(suite_or_null);
    [d setBool:value forKey:[NSString stringWithUTF8String:key]];
}

int gh_screen_prefs_int(const char *suite_or_null, const char *key, int fallback) {
    NSUserDefaults *d = defaults_for(suite_or_null);
    id obj = [d objectForKey:[NSString stringWithUTF8String:key]];
    return obj ? (int)[d integerForKey:[NSString stringWithUTF8String:key]] : fallback;
}

char *gh_screen_prefs_string(const char *suite_or_null, const char *key, const char *fallback) {
    NSUserDefaults *d = defaults_for(suite_or_null);
    NSString *val = [d stringForKey:[NSString stringWithUTF8String:key]];
    if (val) return dup_nsstring(val);
    return fallback ? strdup(fallback) : NULL;
}

char *gh_screen_bundle_wording_path(void) {
    NSString *p = [NSBundle.mainBundle pathForResource:@"wording" ofType:@"json"];
    return dup_nsstring(p);
}

int64_t gh_screen_pasteboard_change_count(void) {
    return (int64_t)GHSessionBoard().changeCount;
}

bool gh_screen_pasteboard_set_string(const char *text) {
    if (!text) return false;
    [GHSessionBoard() clearContents];
    NSString *value = [NSString stringWithUTF8String:text];
    NSPasteboardItem *item = [NSPasteboardItem new];
    [item setString:value forType:NSPasteboardTypeString];
    [item setData:[NSData data] forType:GHGuestCopyType];
    if (![GHSessionBoard() writeObjects:@[item]]) return false;
#ifdef GH_TEST_FULL_DRAG
    dispatch_async(dispatch_get_main_queue(), ^{ GHTestMessage(value); });
#endif
    return true;
}

int gh_screen_test_cursor_builder(void) {
    uint8_t buf[16 * 16 * 4];
    memset(buf, 0xFF, sizeof(buf));
    NSCursor *c = build_guest_cursor(16, 16, 4, 6, 0.5, buf, sizeof(buf));
    if (!c) return -1;
    if (fabs(c.image.size.width - 8.0) > 0.01 || fabs(c.image.size.height - 8.0) > 0.01) return -2;
    if (fabs(c.hotSpot.x - 2.0) > 0.01 || fabs(c.hotSpot.y - 3.0) > 0.01) return -3;
    return 0;
}
