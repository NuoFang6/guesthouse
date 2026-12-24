/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
// Include inside the local AppKit replay after osmose.inc, immediately before its final PASS.
// Window lists and icons as a replaced helper could send them, and callbacks that arrive after
// their window is gone. Build with -fsanitize=address,undefined. Define GH_HOSTILE_BASE to run
// the same checks against a shim without plainIcon, and GH_HOSTILE_SKIP_SCALES to get past the
// scales such a shim stops at.
{
    static int h_failed;
    static _Atomic(int) h_stop;
#define H_CHECK(ok, what) do { \
        if (ok) printf("ok   %s\n", what); else { printf("FAIL %s\n", what); h_failed++; } \
    } while (0)
    NSUInteger (^h_visible)(void) = ^NSUInteger {
        NSUInteger n = 0;
        for (NSWindow *w in NSApp.windows) n += w.visible;
        return n;
    };
    int (^h_actions)(void) = ^{ return resized + focused + closed + minimized + restored + clicked; };
    NSDictionary *(^h_cell)(int, int, NSDictionary *) = ^(int id, int pid, NSDictionary *more) {
        NSMutableDictionary *c = [@{@"id":@(id).stringValue, @"pid":@(pid), @"title":@"T", @"resizable":@YES,
            @"state":@"shown", @"cell":@{@"x":@0,@"y":@0,@"w":@400,@"h":@300}} mutableCopy];
        [c addEntriesFromDictionary:more];
        return c;
    };

    NSUInteger h_before = h_visible();

    // 1. A layout outside a session.
    layout(@[explorer, editor]);
    H_CHECK(h_visible() == h_before && !GHAppsActive() && !ui.presenter.appTargets && ui.window.visible,
        "layout without a session opens no window");

    // 2. Sizes and scales the controller never sends.
    update(&ui, @{@"begin":@YES});
#ifdef GH_HOSTILE_SKIP_SCALES
    for (NSNumber *scale in @[@100]) {
#else
    for (NSNumber *scale in @[@0, @(-100), @1, @100000]) {
#endif
        update(&ui, @{@"scale":scale, @"screen":@{@"w":@0,@"h":@0}, @"cells":@[
            h_cell(11, 1, @{@"cell":@{@"x":@0,@"y":@0,@"w":@0,@"h":@0}}),
            h_cell(12, 1, @{@"cell":@{@"x":@(-5),@"y":@(INT32_MIN),@"w":@(INT32_MAX),@"h":@(INT32_MAX)}}),
            h_cell(13, 1, @{@"cell":@{@"x":@0,@"y":@0,@"w":@(INT32_MIN),@"h":@1}}),
            @{@"pid":@1, @"title":@"no id"}, @{@"id":@"", @"pid":@1}]});
    }
    H_CHECK(windows.count == 0 && ui.presenter.appTargets.count == 0, "sizes outside the limits get no window");
    update(&ui, @{@"scale":@100, @"screen":@{@"w":@8192,@"h":@8192}, @"cells":@[
        h_cell(14, 1, @{@"cell":@{@"x":@0,@"y":@0,@"w":@8192,@"h":@8192}})]});
    [windows[@"14"] layoutIfNeeded];
    CGSize h_draw = viewOf(windows[@"14"]).picture.drawableSize;
    printf("largest window %.0fx%.0f points, drawable %.0fx%.0f\n", windows[@"14"].contentView.bounds.size.width,
        windows[@"14"].contentView.bounds.size.height, h_draw.width, h_draw.height);
    GHCellView *large = viewOf(windows[@"14"]);
    CGFloat backing = large.window.backingScaleFactor ?: 1;
    [large setBoundsSize:NSMakeSize(8192 / backing, 8192 / backing)];
    [large layout];
    h_draw = large.picture.drawableSize;
    H_CHECK(h_draw.width <= 8192 && h_draw.height <= 8192 && h_draw.width * h_draw.height <= 5120.0 * 2880,
        "an oversized crop gets at most one desktop of drawable pixels");
    large.cell = h_cell(14, 1, @{@"cell":@{@"x":@0,@"y":@0,@"w":@5120,@"h":@2880}});
    [large setBoundsSize:NSMakeSize(5120 / backing, 2880 / backing)];
    [large layout];
    H_CHECK(CGSizeEqualToSize(large.picture.drawableSize, CGSizeMake(5120, 2880)) &&
        large.picture.contentsScale == backing, "one Mac pixel for each pixel of a 5K guest desktop");

    // A window widened during a live resize, before Windows supplies more
    // pixels. On a 1x display double the bounds to request the same number
    // of pixels as a 2x display. Hold the layer's three actual Metal textures.
    update(&ui, @{@"scale":@100, @"screen":@{@"w":@1920,@"h":@1080}, @"cells":@[
        h_cell(15, 1, @{@"cell":@{@"x":@0,@"y":@0,@"w":@800,@"h":@450}})]});
    GHCellView *h_probe = viewOf(windows[@"15"]);
    CGFloat h_scale = h_probe.window.backingScaleFactor ?: 1;
    [h_probe setBoundsSize:NSMakeSize(400 / h_scale, 700 / h_scale)];
    [h_probe layout];
    H_CHECK(CGSizeEqualToSize(h_probe.picture.drawableSize, CGSizeMake(400, 225)) &&
        [h_probe.picture.contentsGravity isEqual:kCAGravityResizeAspect], "a narrow resize keeps the crop's proportions");
    [h_probe setBoundsSize:NSMakeSize(1600 / h_scale, 900 / h_scale)];
    [h_probe layout];
    [CATransaction flush];
    @autoreleasepool {
        NSMutableArray *held = [NSMutableArray array];
        NSUInteger allocated = 0, surface = 0, pixels = 0;
        for (NSUInteger i = 0; i < h_probe.picture.maximumDrawableCount; i++) {
            id<CAMetalDrawable> draw = [h_probe.picture nextDrawable];
            if (!draw) break;
            [held addObject:draw];
            id<MTLTexture> tex = draw.texture;
            allocated += tex.allocatedSize;
            if (tex.iosurface) surface += IOSurfaceGetAllocSize(tex.iosurface);
            pixels += tex.width * tex.height;
        }
        CGSize draw = h_probe.picture.drawableSize;
        printf("S11 guest=800x450 requested=1600x900 backing=%.1f drawable=%.0fx%.0f count=%lu BGRA=%lu allocatedSize=%lu IOSurface=%lu bytes\n",
            h_scale, draw.width, draw.height, (unsigned long)held.count, (unsigned long)pixels * 4,
            (unsigned long)allocated, (unsigned long)surface);
        H_CHECK(held.count == 3, "three drawables measured together");
#ifndef GH_OSMOSE_BEFORE_CAP
        H_CHECK(draw.width == 800 && draw.height == 450 && pixels == 3 * 800 * 450,
            "the layer scales the guest crop without extra drawable pixels");
        h_probe.cell = h_cell(15, 1, @{@"cell":@{@"x":@0,@"y":@0,@"w":@401,@"h":@199}});
        [h_probe layout];
        draw = h_probe.picture.drawableSize;
        H_CHECK(draw.width <= 401 && draw.height <= 199, "a smaller source caps both dimensions during resize");
#endif
    }

    // 3. Callbacks into a view whose window the guest removed.
    layout(@[explorer, editor]);
    GHCellView *h_gone = viewOf(windows[@"2"]);
    NSWindow *h_gone_window = windows[@"2"];
    layout(@[explorer]);
    int h_calls = h_actions(), h_keys = keys + ups;
    NSNotification *h_note = [NSNotification notificationWithName:NSWindowDidResizeNotification object:h_gone_window];
    NSEvent *h_click = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDown location:NSMakePoint(40,40)
        modifierFlags:0 timestamp:0 windowNumber:0 context:nil eventNumber:1 clickCount:1 pressure:1];
    [h_gone mouseDown:h_click]; [h_gone mouseDragged:h_click]; [h_gone mouseUp:h_click];
    [h_gone rightMouseDown:h_click]; [h_gone rightMouseUp:h_click]; [h_gone mouseMoved:h_click];
    [h_gone keyDown:late]; [h_gone keyUp:late]; [h_gone performKeyEquivalent:late];
    [h_gone windowDidBecomeKey:h_note]; [h_gone windowDidResignKey:h_note]; [h_gone windowDidResize:h_note];
    [h_gone windowWillBeginSheet:h_note]; [h_gone windowDidEndSheet:h_note];
    [h_gone windowWillMiniaturize:h_note]; [h_gone windowDidDeminiaturize:h_note];
    [h_gone viewDidEndLiveResize]; [h_gone windowShouldClose:h_gone_window]; [h_gone acceptFocus];
    H_CHECK(h_actions() == h_calls && keys + ups == h_keys && !h_gone.pendingKeys,
        "a removed window sends nothing to Windows");
    h_gone = nil; h_gone_window = nil;

    // 4. The same handle for another process, and a window that turns into a popup.
    layout(@[h_cell(2, 2, @{}), h_cell(1, 1, @{})]);
    NSWindow *h_first = windows[@"2"];
    layout(@[h_cell(2, 99, @{}), h_cell(1, 1, @{})]);
    H_CHECK(windows[@"2"] && windows[@"2"] != h_first && !h_first.visible, "a reused handle gets a new window");
    layout(@[h_cell(2, 99, @{@"popup":@YES, @"parent":@"1", @"rel":@{@"x":@0,@"y":@0}}), h_cell(1, 1, @{})]);
    H_CHECK(windows[@"2"].styleMask == NSWindowStyleMaskBorderless && windows[@"2"].parentWindow == windows[@"1"],
        "a handle that becomes a popup is rebuilt");

    // 5. Owner and parent loops.
    layout(@[h_cell(1, 1, @{@"owner":@"2"}), h_cell(2, 1, @{@"owner":@"3"}), h_cell(3, 1, @{@"owner":@"1"}),
        h_cell(4, 1, @{@"owner":@"4"}), h_cell(5, 1, @{@"popup":@YES, @"parent":@"5"}),
        h_cell(6, 1, @{@"popup":@YES, @"parent":@"7"}), h_cell(7, 1, @{@"popup":@YES, @"parent":@"6"})]);
    BOOL h_loop = NO;
    for (NSWindow *w in windows.allValues) {
        int depth = 0;
        for (NSWindow *up = w.parentWindow; up && depth < 40; up = up.parentWindow) depth++;
        h_loop |= depth >= 40;
    }
    H_CHECK(!h_loop && windows.count == 7, "owner and parent loops end");

    // 5b. An owner that goes, or changes its process, while its dialog stays.
    NSUInteger (^h_strays)(void) = ^NSUInteger {
        NSUInteger n = 0;
        for (NSWindow *w in NSApp.windows) n += w.visible && w != ui.window && w != waiting && ![windows.allValues containsObject:w];
        return n;
    };
    layout(@[]);
    H_CHECK(h_strays() == 0, "no window outlives the loops");
    layout(@[h_cell(1, 1, @{}), h_cell(2, 1, @{@"owner":@"1"})]);
    layout(@[h_cell(2, 1, @{@"owner":@"1"})]);
    H_CHECK(h_strays() == 0 && windows.count == 1 && windows[@"2"].visible, "a dialog outlives its owner alone");
    layout(@[h_cell(1, 1, @{}), h_cell(2, 1, @{@"owner":@"1"})]);
    layout(@[h_cell(1, 7, @{}), h_cell(2, 1, @{@"owner":@"1"})]);
    H_CHECK(h_strays() == 0 && windows[@"2"].parentWindow == windows[@"1"] && windows[@"2"].visible,
        "a dialog moves to its owner's new window");
    layout(@[]);
    H_CHECK(h_strays() == 0, "every window closes with an empty layout");

    // 6. A popup has no title bar. The host layer supplies its marker.
    layout(@[h_cell(1, 1, @{}), h_cell(2, 1, @{@"popup":@YES, @"parent":@"1", @"title":@"",
        @"rel":@{@"x":@(-8192),@"y":@8192}, @"cell":@{@"x":@0,@"y":@0,@"w":@900,@"h":@500}})]);
    NSWindow *h_popup = windows[@"2"];
    printf("popup: borderless=%d shadow=%d level=%ld title='%s' frame=%s parent=%s\n",
        h_popup.styleMask == NSWindowStyleMaskBorderless, h_popup.hasShadow, (long)h_popup.level,
        h_popup.title.UTF8String, NSStringFromRect(h_popup.frame).UTF8String,
        NSStringFromRect(windows[@"1"].frame).UTF8String);
    H_CHECK(h_popup.contentView.layer.borderWidth == 1 && h_popup.contentView.layer.borderColor &&
        windows[@"1"].contentView.layer.borderWidth == 0, "only the popup has a one-point host border");
    H_CHECK(h_popup.level == NSNormalWindowLevel && !h_popup.canBecomeKeyWindow,
        "a popup stays at the normal level and takes no keys");
    NSWindowCollectionBehavior menuFlags = NSWindowCollectionBehaviorTransient | NSWindowCollectionBehaviorIgnoresCycle;
    H_CHECK((h_popup.collectionBehavior & menuFlags) == menuFlags && h_popup.excludedFromWindowsMenu,
        "popups stay out of Mission Control and window cycling");
    H_CHECK(NSContainsRect(windows[@"1"].screen.visibleFrame, h_popup.frame) &&
        viewOf(h_popup).picture.contentsScale == windows[@"1"].backingScaleFactor,
        "a far-off popup fits its parent's display at that display's scale");
    NSDictionary *menu = h_cell(2, 1, @{@"popup":@YES, @"parent":@"1", @"rel":@{@"x":@30, @"y":@30}});
    NSDictionary *subMenu = h_cell(3, 1, @{@"popup":@YES, @"parent":@"2", @"rel":@{@"x":@15, @"y":@15}});
    layout(@[subMenu, menu, h_cell(1, 1, @{})]);
    NSRect h_menu = [h_popup convertRectToScreen:h_popup.contentView.bounds];
    H_CHECK(windows[@"3"].parentWindow == h_popup && h_popup.parentWindow == windows[@"1"] &&
        fabs(NSMinX(windows[@"3"].frame) - NSMinX(h_menu) - 15 / viewOf(h_popup).ratio) <= 1,
        "a submenu arriving first uses its parent's final position");
    [windows[@"1"] orderOut:nil];
    layout(@[menu, h_cell(1, 1, @{})]);
    H_CHECK(!windows[@"1"].visible && !h_popup.visible && !h_popup.parentWindow,
        "a popup leaves a locally hidden parent alone");
    layout(@[subMenu, menu, h_cell(1, 1, @{@"state":@"covered"})]);
    H_CHECK(!windows[@"1"].visible && !h_popup.visible && !h_popup.parentWindow &&
        !windows[@"3"].visible && !windows[@"3"].parentWindow && !ui.presenter.appTargets.count,
        "popups cannot bring a hidden parent back");

    // 7. Thirty-two windows that change their process with every layout.
    double h_worst = 0, h_start = CACurrentMediaTime();
    for (int round = 0; round < 6; round++) @autoreleasepool {
        NSMutableArray *many = [NSMutableArray array];
        for (int i = 1; i <= 32; i++) [many addObject:h_cell(100 + i, 1000 + round, @{
            @"cell":@{@"x":@((i % 8) * 200),@"y":@((i / 8) * 200),@"w":@200,@"h":@200}})];
        double t = CACurrentMediaTime();
        layout(many);
        [CATransaction flush];
        h_worst = MAX(h_worst, CACurrentMediaTime() - t);
    }
    printf("churn: 6 layouts of 32 rebuilt windows %.0f ms, worst %.0f ms\n",
        (CACurrentMediaTime() - h_start) * 1e3, h_worst * 1e3);
    checkTargets(32);
    H_CHECK(windows.count == 32, "32 windows rebuilt six times");

    // 8. Frames on another thread while the guest adds, removes and renumbers windows.
    NSDictionary *h_left = h_cell(1, 1, @{@"cell":@{@"x":@0,@"y":@0,@"w":@478,@"h":@591}});
    NSDictionary *h_edge = h_cell(2, 2, @{@"cell":@{@"x":@1520,@"y":@780,@"w":@400,@"h":@300}});
    update(&ui, @{@"scale":@150, @"screen":@{@"w":@1920,@"h":@1080}, @"cells":@[h_left, h_edge]});
    GHMetalPresenter *h_presenter = ui.presenter;
    dispatch_semaphore_t h_signal = dispatch_semaphore_create(0);
    dispatch_group_t h_group = dispatch_group_create();
    __block int h_frames = 0;
    dispatch_group_async(h_group, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        bool missing = false;
        while (!h_stop) @autoreleasepool {
            if ([h_presenter presentMetalSlot:0 generation:1 waitValue:0 missingEvent:&missing hostTime:0
                    onCompleted:done onPresented:NULL cbCtx:(__bridge void *)h_signal]) {
                dispatch_semaphore_wait(h_signal, dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC));
                h_frames++;
            } else usleep(500);
        }
    });
    for (int i = 0; i < 240; i++) @autoreleasepool {
        NSArray *cells = i % 4 == 0 ? @[h_left, h_edge] : i % 4 == 1 ? @[h_edge] :
            i % 4 == 2 ? @[h_cell(2, 500 + i, h_edge), h_left] : @[];
        update(&ui, @{@"scale":@(100 + 50 * (i % 3)), @"screen":@{@"w":@1920,@"h":@(i % 7 ? 1080 : 1081)},
            @"cells":cells});
        if (i % 16 == 0) update(&ui, @{@"icon":@"AAAA", @"id":@"2", @"pid":@2});
        [CATransaction flush];
    }
    h_stop = 1;
    dispatch_group_wait(h_group, DISPATCH_TIME_FOREVER);
    printf("frames drawn during 240 layout changes: %d\n", h_frames);
    H_CHECK(h_frames > 0, "frames and layouts ran side by side");

    // 9. Icons.
    layout(@[h_cell(2, 2, @{})]);
    NSData *(^h_png)(int, int, BOOL, BOOL) = ^NSData *(int side, int bits, BOOL interlaced, BOOL profile) {
        NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL pixelsWide:side
            pixelsHigh:side bitsPerSample:bits samplesPerPixel:4 hasAlpha:YES isPlanar:NO
            colorSpaceName:NSDeviceRGBColorSpace bytesPerRow:0 bitsPerPixel:0];
        if (profile) rep = [rep bitmapImageRepByRetaggingWithColorSpace:NSColorSpace.displayP3ColorSpace];
        return [rep representationUsingType:NSBitmapImageFileTypePNG
            properties:interlaced ? @{NSImageInterlaced:@YES} : @{}];
    };
    BOOL (^h_has)(NSData *, const char *) = ^BOOL(NSData *data, const char *type) {
        return [data rangeOfData:[NSData dataWithBytes:type length:4] options:0
            range:NSMakeRange(0, data.length)].location != NSNotFound;
    };
    GHScreenUI *h_ui = &ui;
    void (^h_send)(NSData *) = ^(NSData *data) {
        update(h_ui, @{@"icon":[data base64EncodedStringWithOptions:0], @"id":@"2", @"pid":@2});
    };
    GHCellView *h_view = viewOf(windows[@"2"]);
    NSData *h_good = h_png(64, 8, NO, NO);
    h_send(h_good);
    NSImage *h_icon = h_view.icon;
    H_CHECK(h_icon != nil, "a plain 64x64 icon is shown");
    NSImage *h_marked = dockIcon(h_icon);
    NSBitmapImageRep *h_pixels = [NSBitmapImageRep imageRepWithData:h_marked.TIFFRepresentation];
    H_CHECK(guesthouseBadge() && h_marked != h_icon && windows[@"2"].miniwindowImage != h_icon &&
        [h_pixels colorAtX:h_pixels.pixelsWide * 50 / 64 y:h_pixels.pixelsHigh * 50 / 64].alphaComponent > 0.5,
        "Guesthouse badge remains visible in the lower right of a blank guest icon");
    h_send(h_png(64, 8, YES, NO));
    H_CHECK(h_view.icon == h_icon, "an interlaced icon is refused");
    h_send(h_png(64, 16, NO, NO));
    H_CHECK(h_view.icon == h_icon, "a 16-bit icon is refused");
    NSMutableData *h_cut = [h_good mutableCopy];
    h_cut.length -= 12;
    h_send(h_cut);
    H_CHECK(h_view.icon == h_icon, "an icon without its end is refused");
    NSMutableData *h_long = [h_good mutableCopy];
    ((unsigned char *)h_long.mutableBytes)[33] = 0xff; // The chunk after the header claims 4 GiB.
    h_send(h_long);
    H_CHECK(h_view.icon == h_icon, "a chunk longer than the icon is refused");
    update(&ui, @{@"icon":@"*not base64*", @"id":@"2", @"pid":@2});
    update(&ui, @{@"icon":@"", @"id":@"404", @"pid":@2});
    update(&ui, @{@"icon":[h_good base64EncodedStringWithOptions:0], @"id":@"2", @"pid":@3});
    H_CHECK(h_view.icon == h_icon, "icons for another process or no window change nothing");
    NSData *h_profile = h_png(64, 8, NO, YES);
    printf("icon with a colour profile: %lu bytes, iCCP chunk %d\n", (unsigned long)h_profile.length,
        h_has(h_profile, "iCCP"));
#ifndef GH_HOSTILE_BASE
    NSData *h_plain = plainIcon(h_profile);
    H_CHECK(h_plain && !h_has(h_plain, "iCCP") && !h_has(h_plain, "gAMA") && !h_has(h_plain, "tEXt") &&
        windowIcon(h_profile), "only the header and pixels of an icon reach the decoder");
#endif

    // 10. A very long title in the Dock menu.
    NSString *h_title = [@"" stringByPaddingToLength:256 withString:@"W👩‍👩‍👧" startingAtIndex:0];
    layout(@[h_cell(2, 2, @{@"title":h_title}), h_cell(3, 3, @{@"title":h_title, @"state":@"covered",
        @"cell":@{@"x":@0,@"y":@0,@"w":@0,@"h":@0}})]);
    NSUInteger h_widest = 0;
    for (NSMenuItem *item in GHAppsDockMenu().itemArray) h_widest = MAX(h_widest, item.title.length);
    printf("longest Dock menu title %lu units, window title %lu units\n", (unsigned long)h_widest,
        (unsigned long)windows[@"2"].title.length);
    H_CHECK(h_widest <= 90, "Dock menu titles are short");

    // 11. A program name is never a preferences key or a path.
    layout(@[]);
    NSString *oldFolder = machineFolder;
    machineFolder = NSUUID.UUID.UUIDString;
    NSUserDefaults *defaults = NSUserDefaults.standardUserDefaults;
    NSString *key = positionsKey();
    NSDictionary *h_program = h_cell(11, 42, @{@"app":@"../../odd"});
    [defaults setObject:@[@{@"app":@"../../odd", @"frame":@"{{-600000, 0}, {400, 300}}"}] forKey:key];
    layout(@[h_program]);
    NSWindow *h_doc = windows[@"11"];
    H_CHECK(NSContainsRect(h_doc.screen.visibleFrame, h_doc.frame),
        "a position saved on a missing monitor does not hide a program");
    [defaults setObject:@[@1, @{@"app":@"../../odd", @"frame":@42}] forKey:key];
    H_CHECK(NSIsEmptyRect(savedFrame(programOf(h_program))), "a malformed saved frame is ignored");
    GHCellView *h_doc_view = viewOf(h_doc);
    for (int i = 0; i < 40; ++i) {
        h_doc_view.cell = h_cell(11, 42, @{@"exe":@(i).stringValue});
        rememberWindow(h_doc);
    }
    H_CHECK(positions().count == 32 && NSIsEmptyRect(savedFrame(@"0")) && !NSIsEmptyRect(savedFrame(@"39")),
        "a machine remembers at most 32 programs, newest first");
    layout(@[]);
    [defaults removeObjectForKey:key];
    machineFolder = oldFolder;
    // 12. Note pill stays inside the cell view and clears when returning to the desktop.
    layout(@[h_cell(2, 2, @{})]);
    NSUInteger h_before_note = h_visible();
    GHAppsSetNote(@"Copied to Windows Desktop");
    H_CHECK(h_visible() == h_before_note && noteCell != nil && !noteCell.notePill.hidden,
        "Osmose note pill opens no extra window");

    // 13. Menus skip hidden/removed windows and ignore stale menu items cleanly.
    NSMenu *h_bar = GHAppsBuildMainMenu();
    NSMenu *h_winMenu = [h_bar itemAtIndex:3].submenu;
    [h_winMenu.delegate menuNeedsUpdate:h_winMenu];
    NSMenuItem *h_stale = [h_winMenu itemAtIndex:[h_winMenu indexOfItemWithRepresentedObject:@"2"]];
    assert(h_stale != nil);
    [windows[@"2"] orderOut:nil];
    [h_winMenu.delegate menuNeedsUpdate:h_winMenu];
    H_CHECK([h_winMenu indexOfItemWithRepresentedObject:@"2"] == -1 &&
            [GHAppsDockMenu() indexOfItemWithRepresentedObject:@"2"] == -1,
        "hidden windows stay out of Window and Dock menus");
    int h_menuActions = h_actions();
    layout(@[]);
    H_CHECK(![menuTarget validateMenuItem:h_stale] && [menuTitle(nil) isEqual:@"Windows"],
        "stale menu items are invalid and untitled windows get a fallback title");
    [menuTarget raise:h_stale];
    H_CHECK(h_actions() == h_menuActions, "activating a stale Osmose menu item sends nothing");

    update(&ui, @{@"desktop":@YES});
    H_CHECK(!GHAppsActive() && noteCell == nil && ui.window.visible && h_visible() == h_before,
        "the desktop returns with no window left");
    [h_winMenu.delegate menuNeedsUpdate:h_winMenu];
    NSMenuItem *h_deskItem = nil;
    for (NSMenuItem *it in h_winMenu.itemArray) if (it.action == @selector(raiseWindow:)) h_deskItem = it;
    H_CHECK(h_deskItem && [h_deskItem.representedObject isKindOfClass:NSNumber.class],
        "Show Screen Window menu item stores windowNumber rather than retaining NSWindow");
    printf("hostile layouts: %d failed\n", h_failed);
    assert(h_failed == 0);
#undef H_CHECK
}
